// 浏览器设置分区：可用性探测与 WSL/平台安装引导、Chromium 引擎与外部 CDP 校验、
// 无头模式、Profile 持久化与一键重置、视口/空闲超时与域名黑名单。

import {
  AlertTriangleIcon,
  CheckCircle2Icon,
  CheckIcon,
  Loader2Icon,
  RefreshCwIcon,
  Trash2Icon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { AnimatedHeight, FoldPanel, useDelayedFlag } from "@/components/common/motion";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useT } from "@/lib/i18n";
import { setPath } from "@/lib/settings-doc";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type {
  BrowserCandidateInfo,
  BrowserResetProfileResult,
  BrowserTestResult,
  SettingsDocument,
} from "@/protocol/types";
import { useBrowserProbe } from "./discovery";
import { FieldRow, fieldValues, isFieldOverridden, SettingRow } from "./field";
import { Card, ModelSelectorRow } from "./sections";
import { SegmentedControl, useTextDraft } from "./settings-controls";
import { SettingsLoading } from "./settings-loading";
import {
  captureExecutableWrite,
  selectBrowser,
  useSettings,
  writeField,
  writeSettings,
} from "./settings-store";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function testSummary(res: BrowserTestResult, fallback: string): string {
  if (res.name && res.version) return `${res.name} ${res.version}`;
  if (res.name) return res.name;
  if (res.version) return res.version;
  return res.path ?? fallback;
}

export function BrowserSection({ doc }: { doc: SettingsDocument }) {
  const t = useT();
  const scope = useSettings((state) => state.scope);
  const { data: probe, loading: probing, error: probeError, load: runProbe } = useBrowserProbe();
  const showRefresh = useDelayedFlag(probing && Boolean(probe));

  // 自定义可执行路径与外部 CDP URL 草稿态
  const enabledVal = fieldValues(doc, ["tools", "browser", "enabled"]);
  const execVal = fieldValues(doc, ["tools", "browser", "executable"]);
  const cdpVal = fieldValues(doc, ["tools", "browser", "cdp_url"]);
  const headlessVal = fieldValues(doc, ["tools", "browser", "headless"]);
  const profileVal = fieldValues(doc, ["tools", "browser", "profile_mode"]);
  const widthVal = fieldValues(doc, ["tools", "browser", "viewport_width"]);
  const heightVal = fieldValues(doc, ["tools", "browser", "viewport_height"]);
  const idleVal = fieldValues(doc, ["tools", "browser", "idle_timeout_secs"]);
  const modelField = doc.fields.find(
    (f) =>
      f.path.length === 3 &&
      f.path[0] === "models" &&
      f.path[1] === "roles" &&
      f.path[2] === "browser",
  );
  const denyDomainsField = doc.fields.find(
    (f) => f.path.join(".") === "tools.browser.deny_domains",
  );

  const enabled = Boolean(enabledVal.explicit ?? enabledVal.fallback ?? true);
  const executable = String(execVal.explicit ?? execVal.fallback ?? "auto") || "auto";
  const cdpUrl = String(cdpVal.explicit ?? cdpVal.fallback ?? "").trim();
  const autoSelected = !cdpUrl && executable === "auto";
  const headless = Boolean(headlessVal.explicit ?? headlessVal.fallback ?? true);
  const profileMode =
    String(profileVal.explicit ?? profileVal.fallback ?? "persistent") === "ephemeral"
      ? "ephemeral"
      : "persistent";
  const viewportWidth = Number(widthVal.explicit ?? widthVal.fallback ?? 1280);
  const viewportHeight = Number(heightVal.explicit ?? heightVal.fallback ?? 800);
  const idleTimeout = Number(idleVal.explicit ?? idleVal.fallback ?? 300);

  const [customPath, setCustomPath] = useTextDraft(executable === "auto" ? "" : executable);
  const [cdpDraft, setCdpDraft] = useTextDraft(cdpUrl);
  const [widthDraft, setWidthDraft] = useTextDraft(String(viewportWidth));
  const [heightDraft, setHeightDraft] = useTextDraft(String(viewportHeight));
  const [idleDraft, setIdleDraft] = useTextDraft(String(idleTimeout));

  const [testingExec, setTestingExec] = useState(false);
  const [execFeedback, setExecFeedback] = useState<{ ok: boolean; text: string } | null>(null);
  const [testingCdp, setTestingCdp] = useState(false);
  const showExecTest = useDelayedFlag(testingExec);
  const showCdpTest = useDelayedFlag(testingCdp);
  const [cdpFeedback, setCdpFeedback] = useState<{ ok: boolean; text: string } | null>(null);

  // Profile 重置确认对话（分常规确认与运行中强制关闭二次确认）
  const [resetOpen, setResetOpen] = useState(false);
  const [resetBusyWarning, setResetBusyWarning] = useState<string | null>(null);
  const [resetting, setResetting] = useState(false);

  useEffect(() => {
    void runProbe();
  }, [runProbe]);

  const handleSelectBrowser = (value?: string) => {
    setExecFeedback(null);
    setCustomPath(null);
    setCdpFeedback(null);
    setCdpDraft(null);
    void selectBrowser(value);
  };

  const handleTestExecutable = async (target: string, applyAfter: boolean) => {
    const trimmed = target.trim();
    if (!trimmed) return;
    const apply = captureExecutableWrite(["tools", "browser", "executable"]);
    setTestingExec(true);
    setExecFeedback(null);
    try {
      const res = await rpc.call<BrowserTestResult>("browser/test", { executable: trimmed });
      if (res.ok) {
        const text = t("brs.test_ok", { summary: testSummary(res, trimmed) });
        if (applyAfter) {
          if (!(await apply(trimmed))) return;
          setCustomPath(null);
        }
        setExecFeedback({ ok: true, text });
      } else {
        setExecFeedback({
          ok: false,
          text: t("brs.test_failed", { error: res.error ?? "unknown error" }),
        });
      }
    } catch (error) {
      setExecFeedback({ ok: false, text: t("brs.test_failed", { error: errorText(error) }) });
    } finally {
      setTestingExec(false);
    }
  };

  const handleTestCdp = async () => {
    const trimmed = cdpDraft.trim();
    if (!trimmed) return;
    setTestingCdp(true);
    setCdpFeedback(null);
    try {
      const res = await rpc.call<BrowserTestResult>("browser/test", { cdp_url: trimmed });
      if (res.ok) {
        setCdpFeedback({
          ok: true,
          text: t("brs.test_ok", { summary: testSummary(res, trimmed) }),
        });
      } else {
        setCdpFeedback({
          ok: false,
          text: t("brs.test_failed", { error: res.error ?? "unknown error" }),
        });
      }
    } catch (error) {
      setCdpFeedback({ ok: false, text: t("brs.test_failed", { error: errorText(error) }) });
    } finally {
      setTestingCdp(false);
    }
  };

  const commitCdp = () => {
    const trimmed = cdpDraft.trim();
    setCdpDraft(null);
    if (trimmed === cdpUrl) return;
    void writeField(["tools", "browser", "cdp_url"], trimmed || (cdpVal.fallback ? "" : undefined));
  };

  const commitViewport = () => {
    const w = Math.round(Number(widthDraft));
    const h = Math.round(Number(heightDraft));
    const nextW =
      Number.isFinite(w) && w >= 320 && w <= 3840 && w !== viewportWidth ? w : undefined;
    const nextH =
      Number.isFinite(h) && h >= 240 && h <= 2160 && h !== viewportHeight ? h : undefined;
    setWidthDraft(null);
    setHeightDraft(null);
    if (nextW !== undefined || nextH !== undefined) {
      void writeSettings((current) => {
        let next = current;
        if (nextW !== undefined)
          next = setPath(next, ["tools", "browser", "viewport_width"], nextW);
        if (nextH !== undefined)
          next = setPath(next, ["tools", "browser", "viewport_height"], nextH);
        return next;
      });
    }
  };

  const commitIdleTimeout = () => {
    const secs = Math.round(Number(idleDraft));
    setIdleDraft(null);
    if (Number.isFinite(secs) && secs >= 10 && secs <= 86400 && secs !== idleTimeout) {
      void writeField(["tools", "browser", "idle_timeout_secs"], secs);
    }
  };

  const runResetProfile = async (force: boolean) => {
    setResetting(true);
    try {
      const res = await rpc.call<BrowserResetProfileResult>("browser/reset_profile", { force });
      if (res.ok) {
        setResetOpen(false);
        setResetBusyWarning(null);
        toast.success(t("brs.reset_done"));
      } else if (res.warning && !force) {
        setResetBusyWarning(res.warning);
      } else {
        toast.error(t("brs.reset_failed", { error: res.warning ?? "unknown error" }));
      }
    } catch (error) {
      toast.error(t("brs.reset_failed", { error: errorText(error) }));
    } finally {
      setResetting(false);
    }
  };

  const candidates: BrowserCandidateInfo[] = probe?.candidates ?? [];
  const originLabel = ({ origin }: BrowserCandidateInfo) => {
    if (origin === "cdp") return "CDP";
    return origin === "windows_host" ? t("brs.origin_windows") : t("brs.origin_local");
  };
  const selectedBrowser = candidates.find((cand) =>
    cand.origin === "cdp" ? cand.path === cdpUrl : !cdpUrl && cand.path === executable,
  );
  const resolved = autoSelected ? probe?.resolved : selectedBrowser;

  return (
    <div className="space-y-6">
      {/* 1. 可用性状态与诊断卡 */}
      <section className="space-y-2">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2">
            <h3 className="text-xs font-medium text-text-tertiary">{t("brs.status_heading")}</h3>
            {probe && probe.wsl_mode !== "not_wsl" && (
              <Badge variant="secondary">
                {probe.wsl_mode === "mirrored" ? t("brs.wsl_mirrored") : t("brs.wsl_nat")}
              </Badge>
            )}
          </div>
          <Button
            size="xs"
            variant="secondary"
            disabled={probing}
            onClick={() => void runProbe(true)}
          >
            <RefreshCwIcon className={showRefresh ? "animate-spin" : undefined} />
            {t("brs.rescan")}
          </Button>
        </div>

        <Card>
          <AnimatedHeight>
            <div className="flex min-h-[4.5rem] flex-col justify-center py-3.5" aria-busy={probing}>
              {probeError && (
                <p className="text-ui text-destructive">
                  {t("brs.probe_failed", { error: probeError })}
                </p>
              )}
              {!probe ? (
                !probeError && (
                  <SettingsLoading label={t("brs.scanning")} className="justify-start py-0" />
                )
              ) : !autoSelected && !resolved ? (
                <p className="text-ui text-muted-foreground">{t("brs.target_configured")}</p>
              ) : resolved?.usable ? (
                <div className="moc-fade-in space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <CheckCircle2Icon className="size-4 shrink-0 text-success" />
                    <span className="text-sm font-medium text-foreground">
                      {resolved.name}
                      {resolved.version ? ` ${resolved.version}` : ""}
                    </span>
                    <span className="rounded-md bg-success/10 px-1.5 py-0.5 text-2xs font-medium text-success">
                      {t("brs.detected_ok")}
                    </span>
                    <Badge variant="secondary">{originLabel(resolved)}</Badge>
                  </div>
                  <p
                    className="truncate font-mono text-xs text-text-tertiary"
                    title={resolved.path}
                  >
                    {resolved.path}
                  </p>
                </div>
              ) : (
                <div className="moc-fade-in space-y-2">
                  <div className="flex items-center gap-2">
                    <AlertTriangleIcon className="size-4 shrink-0 text-warn" />
                    <span className="text-sm font-medium text-warn">
                      {candidates.some((cand) => cand.origin === "cdp")
                        ? t("brs.cdp_only")
                        : t("brs.detected_none")}
                    </span>
                  </div>
                  {probe?.guidance && (
                    <p className="rounded-lg bg-warn/10 px-3 py-2 text-xs leading-5 whitespace-pre-wrap text-muted-foreground">
                      {probe.guidance}
                    </p>
                  )}
                </div>
              )}
            </div>
          </AnimatedHeight>
        </Card>
      </section>

      {/* 2. 引擎与连接配置 */}
      <section className="space-y-2">
        <h3 className="text-xs font-medium text-text-tertiary">{t("brs.engine_heading")}</h3>
        <Card>
          <SettingRow
            label={t("brs.enabled_label")}
            description={t("brs.enabled_desc")}
            overridden={isFieldOverridden(enabledVal.explicit, enabledVal.fallback, scope)}
            onReset={() => void writeField(["tools", "browser", "enabled"], undefined)}
            compactControl
          >
            <Switch
              checked={enabled}
              onCheckedChange={(checked) =>
                void writeField(["tools", "browser", "enabled"], checked)
              }
              aria-label={t("brs.enabled_label")}
            />
          </SettingRow>

          {modelField && (
            <ModelSelectorRow field={modelField} doc={doc} label={t("brs.model_label")} />
          )}

          <SettingRow
            label={t("brs.executable_label")}
            description={t("brs.executable_desc")}
            overridden={execVal.explicit !== undefined || cdpVal.explicit !== undefined}
            onReset={() => handleSelectBrowser()}
            wide
          >
            <div className="space-y-2.5">
              {/* Auto + 已探测候选列表 */}
              <AnimatedHeight className="rounded-lg bg-background ring-1 ring-inset ring-border-subtle">
                <div className="divide-y divide-border-subtle">
                  <button
                    type="button"
                    disabled={testingExec || testingCdp}
                    aria-pressed={autoSelected}
                    onClick={() => handleSelectBrowser("auto")}
                    className={cn(
                      "flex w-full items-center justify-between gap-3 px-3 py-2 text-left text-ui transition-colors hover:bg-surface-hover",
                      autoSelected && "bg-accent",
                    )}
                  >
                    <div className="min-w-0">
                      <div className="font-medium text-foreground">{t("brs.auto_option")}</div>
                      {probe?.resolved && (
                        <div className="truncate font-mono text-2xs text-text-tertiary">
                          {probe.resolved.name}
                          {probe.resolved.version ? ` ${probe.resolved.version}` : ""} ·{" "}
                          {probe.resolved.path}
                        </div>
                      )}
                    </div>
                    {autoSelected && (
                      <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />
                    )}
                  </button>

                  {candidates.map((cand) => {
                    const selected = selectedBrowser === cand;
                    return (
                      <button
                        key={`${cand.origin}:${cand.path}`}
                        type="button"
                        disabled={testingExec || testingCdp || !cand.usable}
                        aria-pressed={selected}
                        onClick={() => handleSelectBrowser(cand.path)}
                        className={cn(
                          "flex w-full items-center justify-between gap-3 px-3 py-2 text-left text-ui transition-colors",
                          cand.usable ? "hover:bg-surface-hover" : "cursor-not-allowed opacity-60",
                          selected && "bg-accent",
                        )}
                      >
                        <div className="moc-fade-in min-w-0 space-y-0.5">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span className="font-medium text-foreground">
                              {cand.name}
                              {cand.version ? ` ${cand.version}` : ""}
                            </span>
                            <Badge variant="secondary">{originLabel(cand)}</Badge>
                            {!cand.usable && (
                              <span className="rounded-md bg-warn/10 px-1.5 py-0.5 text-2xs text-warn">
                                {t("brs.unusable_badge")}
                              </span>
                            )}
                          </div>
                          <div
                            className="truncate font-mono text-2xs text-text-tertiary"
                            title={cand.path}
                          >
                            {cand.path}
                          </div>
                          {cand.note && (
                            <div className="text-2xs text-muted-foreground">{cand.note}</div>
                          )}
                        </div>
                        {selected && (
                          <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />
                        )}
                      </button>
                    );
                  })}
                </div>
              </AnimatedHeight>

              {/* 自定义路径 + Test / Apply */}
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  value={customPath}
                  disabled={testingExec}
                  onChange={(event) => {
                    setCustomPath(event.target.value);
                    setExecFeedback(null);
                  }}
                  placeholder={t("brs.custom_path_ph")}
                  autoComplete="off"
                  spellCheck={false}
                  className="h-8 min-w-0 basis-44 flex-1 rounded-lg font-mono text-xs shadow-none"
                />
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={testingExec || !customPath.trim()}
                  onClick={() => void handleTestExecutable(customPath, false)}
                >
                  {showExecTest && <Loader2Icon className="animate-spin" />}
                  {t("brs.test")}
                </Button>
                <Button
                  size="sm"
                  variant="success"
                  disabled={testingExec || !customPath.trim()}
                  onClick={() => void handleTestExecutable(customPath, true)}
                >
                  {t("brs.apply")}
                </Button>
              </div>
              <FoldPanel open={execFeedback !== null}>
                {execFeedback && (
                  <p
                    className={cn("text-xs", execFeedback.ok ? "text-success" : "text-destructive")}
                  >
                    {execFeedback.text}
                  </p>
                )}
              </FoldPanel>
            </div>
          </SettingRow>

          <SettingRow
            label={t("brs.cdp_url_label")}
            description={t("brs.cdp_url_desc")}
            overridden={cdpVal.explicit !== undefined}
            onReset={() => {
              setCdpFeedback(null);
              setCdpDraft(null);
              void writeField(["tools", "browser", "cdp_url"], undefined);
            }}
            wide
          >
            <div className="space-y-2">
              <div className="flex items-center gap-2">
                <Input
                  value={cdpDraft}
                  onChange={(event) => {
                    setCdpDraft(event.target.value);
                    setCdpFeedback(null);
                  }}
                  onBlur={commitCdp}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") event.currentTarget.blur();
                  }}
                  placeholder={t("brs.cdp_url_ph")}
                  autoComplete="off"
                  spellCheck={false}
                  className="h-8 flex-1 rounded-lg font-mono text-xs shadow-none"
                />
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={testingCdp || !cdpDraft.trim()}
                  onClick={() => void handleTestCdp()}
                >
                  {showCdpTest && <Loader2Icon className="animate-spin" />}
                  {t("brs.test")}
                </Button>
              </div>
              <FoldPanel open={cdpFeedback !== null}>
                {cdpFeedback && (
                  <p
                    className={cn("text-xs", cdpFeedback.ok ? "text-success" : "text-destructive")}
                  >
                    {cdpFeedback.text}
                  </p>
                )}
              </FoldPanel>
            </div>
          </SettingRow>
        </Card>
      </section>

      {/* 3. 运行时与隐私策略 */}
      <section className="space-y-2">
        <h3 className="text-xs font-medium text-text-tertiary">{t("brs.runtime_heading")}</h3>
        <Card>
          <SettingRow
            label={t("brs.headless_label")}
            description={cdpUrl ? t("brs.headless_external") : t("brs.headless_desc")}
            overridden={isFieldOverridden(headlessVal.explicit, headlessVal.fallback, scope)}
            onReset={() => void writeField(["tools", "browser", "headless"], undefined)}
            compactControl
          >
            <Switch
              checked={headless}
              disabled={Boolean(cdpUrl)}
              onCheckedChange={(checked) =>
                void writeField(["tools", "browser", "headless"], checked)
              }
              aria-label={t("brs.headless_label")}
            />
          </SettingRow>

          <SettingRow
            label={t("brs.profile_label")}
            description={t("brs.profile_desc")}
            overridden={isFieldOverridden(profileVal.explicit, profileVal.fallback, scope)}
            onReset={() => void writeField(["tools", "browser", "profile_mode"], undefined)}
            compactControl
          >
            <div className="flex flex-wrap items-center justify-end gap-2">
              <SegmentedControl
                value={profileMode}
                ariaLabel={t("brs.profile_label")}
                onChange={(mode) => {
                  if (mode !== profileMode) {
                    void writeField(["tools", "browser", "profile_mode"], mode);
                  }
                }}
                options={[
                  { value: "persistent", label: t("brs.profile_persistent") },
                  { value: "ephemeral", label: t("brs.profile_ephemeral") },
                ]}
              />
              <Button
                size="xs"
                variant="secondary"
                onClick={() => {
                  setResetBusyWarning(null);
                  setResetOpen(true);
                }}
              >
                <Trash2Icon className="size-3.5" />
                {t("brs.reset_profile")}
              </Button>
            </div>
          </SettingRow>

          <SettingRow
            label={t("brs.viewport_label")}
            description={t("brs.viewport_desc")}
            overridden={
              isFieldOverridden(widthVal.explicit, widthVal.fallback, scope) ||
              isFieldOverridden(heightVal.explicit, heightVal.fallback, scope)
            }
            onReset={() => {
              void writeSettings((current) =>
                setPath(
                  setPath(current, ["tools", "browser", "viewport_width"], undefined),
                  ["tools", "browser", "viewport_height"],
                  undefined,
                ),
              );
            }}
            compactControl
          >
            <div className="flex items-center justify-end gap-1.5">
              <Input
                value={widthDraft}
                onChange={(event) => setWidthDraft(event.target.value)}
                onBlur={commitViewport}
                onKeyDown={(event) => {
                  if (event.key === "Enter") event.currentTarget.blur();
                }}
                aria-label="Viewport Width"
                className="h-8 w-20 rounded-lg text-center font-mono text-ui tabular-nums shadow-none"
              />
              <span className="text-xs text-text-tertiary">×</span>
              <Input
                value={heightDraft}
                onChange={(event) => setHeightDraft(event.target.value)}
                onBlur={commitViewport}
                onKeyDown={(event) => {
                  if (event.key === "Enter") event.currentTarget.blur();
                }}
                aria-label="Viewport Height"
                className="h-8 w-20 rounded-lg text-center font-mono text-ui tabular-nums shadow-none"
              />
            </div>
          </SettingRow>

          <SettingRow
            label={t("brs.idle_label")}
            description={t("brs.idle_desc")}
            overridden={isFieldOverridden(idleVal.explicit, idleVal.fallback, scope)}
            onReset={() => void writeField(["tools", "browser", "idle_timeout_secs"], undefined)}
            compactControl
          >
            <div className="flex justify-end">
              <Input
                value={idleDraft}
                onChange={(event) => setIdleDraft(event.target.value)}
                onBlur={commitIdleTimeout}
                onKeyDown={(event) => {
                  if (event.key === "Enter") event.currentTarget.blur();
                }}
                aria-label={t("brs.idle_label")}
                className="h-8 w-24 rounded-lg text-right font-mono text-ui tabular-nums shadow-none"
              />
            </div>
          </SettingRow>

          {denyDomainsField && <FieldRow field={denyDomainsField} doc={doc} />}
        </Card>
      </section>

      <AlertDialog
        open={resetOpen}
        onOpenChange={(open) => {
          if (!resetting) {
            setResetOpen(open);
            if (!open) setResetBusyWarning(null);
          }
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {resetBusyWarning ? t("brs.reset_busy_title") : t("brs.reset_title")}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {resetBusyWarning
                ? t("brs.reset_busy_desc", { warning: resetBusyWarning })
                : t("brs.reset_desc")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={resetting}>{t("common.cancel")}</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              disabled={resetting}
              onClick={(event) => {
                event.preventDefault();
                void runResetProfile(Boolean(resetBusyWarning));
              }}
            >
              {resetting && <Loader2Icon className="animate-spin" />}
              {resetBusyWarning ? t("brs.reset_force") : t("brs.reset_confirm")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}
