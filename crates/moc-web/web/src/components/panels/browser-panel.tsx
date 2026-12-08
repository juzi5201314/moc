// 浏览器工作台：紧凑导航、多页签、人机控制权及共享日志。
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  MoreHorizontalIcon,
  PlusIcon,
  RotateCwIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { controlBrowser, useBrowser } from "@/store/browser";
import { useUi } from "@/store/ui";
import { BrowserCanvas, type ViewportMode } from "./browser-canvas";
import { useBrowserStream } from "./use-browser-stream";

export function normalizeBrowserUrl(value: string): string {
  const url = value.trim();
  if (!url) return "about:blank";
  if (/^(localhost|127(?:\.\d+){3}|\[::1\])(?::\d+)?(?:\/|$)/i.test(url)) return `http://${url}`;
  return /^[a-z][a-z\d+.-]*:/i.test(url) ? url : `https://${url}`;
}

function savedViewport(): ViewportMode {
  try {
    const value = localStorage.getItem("moc.browser.viewport.v1");
    return value === "fit" || value === "mobile" ? value : "desktop";
  } catch {
    return "desktop";
  }
}

export function BrowserPanel({ sessionId }: { sessionId: string }) {
  return <BrowserPanelContent key={sessionId} sessionId={sessionId} />;
}

function BrowserPanelContent({ sessionId }: { sessionId: string }) {
  const t = useT();
  const view = useBrowser((store) => store.bySession[sessionId]);
  const state = view?.state;
  const active = Boolean(state?.active);
  const mode = state?.control_mode ?? "agent";
  const interactive = active && (mode !== "agent" || !state?.agent_busy);
  const waiting = mode === "waiting_for_user" || Boolean(state?.agent_waiting_control);
  const { canvasRef, connected, hasFrame, send } = useBrowserStream(sessionId);
  const [url, setUrl] = useState("");
  const [launching, setLaunching] = useState(false);
  const [viewport, setViewport] = useState<ViewportMode>(savedViewport);
  const [drawer, setDrawer] = useState<"actions" | "console" | "network" | null>(null);
  const editingUrl = useRef(false);
  const draft = sessionId === "draft-session";
  const tabs = state?.tabs ?? [];
  const width = state?.viewport_width || 1280;
  const height = state?.viewport_height || 800;
  const canInput = interactive && connected;

  useEffect(() => {
    if (!editingUrl.current) setUrl(state?.url ?? "");
  }, [state?.url]);

  const control = async (action: "takeover" | "release" | "close") => {
    try {
      await controlBrowser(sessionId, action);
    } catch (error) {
      toast.error(String(error));
    }
  };
  const launch = async () => {
    if (draft || launching) return;
    setLaunching(true);
    try {
      await controlBrowser(sessionId, "launch", normalizeBrowserUrl(url));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setLaunching(false);
    }
  };
  const navigate = () => {
    if (!canInput) return;
    editingUrl.current = false;
    send({ type: "navigate", url: normalizeBrowserUrl(url) });
  };
  const chooseViewport = (value: string) => {
    if (value !== "desktop" && value !== "mobile" && value !== "fit") return;
    setViewport(value);
    try {
      localStorage.setItem("moc.browser.viewport.v1", value);
    } catch {
      /* 存储不可用时本次选择仍生效。 */
    }
    if (value === "desktop")
      send({ type: "set_viewport", width: 1280, height: 800, mobile: false });
    if (value === "mobile") send({ type: "set_viewport", width: 390, height: 844, mobile: true });
  };
  const openSettings = () => useUi.getState().set({ settings: { open: true, section: "browser" } });
  const stateLabel = waiting
    ? t("br.ai_waiting")
    : mode === "human"
      ? t("br.mode_human")
      : state?.agent_busy
        ? t("br.mode_agent")
        : t("br.mode_idle");

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col bg-background">
      {active && (
        <>
          {tabs.length > 1 && (
            <nav
              className="flex shrink-0 items-center gap-1 overflow-x-auto px-2 pt-1"
              aria-label={t("br.tabs")}
            >
              {tabs.map((tab) => (
                <div
                  key={tab.id}
                  className={cn(
                    "flex max-w-44 min-w-20 shrink-0 items-center rounded-md",
                    tab.active && "bg-accent",
                  )}
                >
                  <Button
                    size="xs"
                    variant="ghost"
                    className="min-w-0 flex-1 justify-start"
                    aria-pressed={tab.active}
                    disabled={!canInput}
                    title={tab.url}
                    onClick={() => send({ type: "tab", action: "switch", target_id: tab.id })}
                  >
                    <span className="truncate">{tab.title || tab.url || t("br.new_tab")}</span>
                  </Button>
                  <IconButton
                    label={t("br.close_tab")}
                    disabled={!canInput}
                    onClick={() => send({ type: "tab", action: "close", target_id: tab.id })}
                  >
                    <XIcon className="size-3" />
                  </IconButton>
                </div>
              ))}
              <IconButton
                label={t("br.new_tab")}
                disabled={!canInput}
                onClick={() => send({ type: "tab", action: "new" })}
              >
                <PlusIcon className="size-3.5" />
              </IconButton>
            </nav>
          )}
          <div className="flex h-10 shrink-0 items-center gap-1 px-2">
            <IconButton
              label={t("br.back")}
              disabled={!canInput}
              onClick={() => send({ type: "history", action: "back" })}
            >
              <ArrowLeftIcon className="size-3.5" />
            </IconButton>
            <IconButton
              label={t("br.forward")}
              disabled={!canInput}
              onClick={() => send({ type: "history", action: "forward" })}
            >
              <ArrowRightIcon className="size-3.5" />
            </IconButton>
            <IconButton
              label={t("br.reload")}
              disabled={!canInput}
              onClick={() => send({ type: "history", action: "reload" })}
            >
              <RotateCwIcon className="size-3.5" />
            </IconButton>
            <Input
              value={url}
              aria-label={t("br.url_ph")}
              readOnly={!canInput}
              onChange={(event) => setUrl(event.target.value)}
              onFocus={() => {
                editingUrl.current = true;
              }}
              onBlur={() => {
                editingUrl.current = false;
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.nativeEvent.isComposing) navigate();
                if (event.key === "Escape") {
                  setUrl(state?.url ?? "");
                  event.currentTarget.blur();
                }
              }}
              spellCheck={false}
              className="h-7 min-w-0 flex-1 px-2 font-mono"
            />
            {!waiting && (
              <Button
                size="xs"
                variant={mode === "agent" ? "secondary" : "success"}
                disabled={draft}
                onClick={() => void control(mode === "agent" ? "takeover" : "release")}
              >
                {mode === "agent" ? t("br.takeover") : t("br.return_ai")}
              </Button>
            )}
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button size="icon-xs" variant="ghost" aria-label={t("br.more")}>
                  <MoreHorizontalIcon />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuGroup>
                  <DropdownMenuItem
                    disabled={!canInput}
                    onSelect={() => send({ type: "tab", action: "new" })}
                  >
                    {t("br.new_tab")}
                  </DropdownMenuItem>
                  <DropdownMenuItem
                    disabled={!state?.url}
                    onSelect={() => {
                      void navigator.clipboard
                        .writeText(state?.url ?? "")
                        .catch((error) => toast.error(String(error)));
                    }}
                  >
                    {t("br.copy_url")}
                  </DropdownMenuItem>
                  <DropdownMenuItem
                    disabled={!/^https?:\/\//.test(state?.url ?? "")}
                    onSelect={() => window.open(state?.url, "_blank", "noopener,noreferrer")}
                  >
                    {t("br.open_external")}
                  </DropdownMenuItem>
                </DropdownMenuGroup>
                <DropdownMenuSeparator />
                <DropdownMenuLabel>{t("br.viewport")}</DropdownMenuLabel>
                <DropdownMenuRadioGroup value={viewport} onValueChange={chooseViewport}>
                  <DropdownMenuRadioItem value="desktop" disabled={!canInput}>
                    {t("br.viewport_desktop")}
                  </DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="mobile" disabled={!canInput}>
                    {t("br.viewport_mobile")}
                  </DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="fit" disabled={!canInput}>
                    {t("br.viewport_fit")}
                  </DropdownMenuRadioItem>
                </DropdownMenuRadioGroup>
                <DropdownMenuSeparator />
                <DropdownMenuGroup>
                  <DropdownMenuItem onSelect={openSettings}>
                    {t("br.open_settings")}
                  </DropdownMenuItem>
                  <DropdownMenuItem variant="destructive" onSelect={() => void control("close")}>
                    {t("br.close")}
                  </DropdownMenuItem>
                </DropdownMenuGroup>
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
        </>
      )}
      {active && waiting && (
        <Alert className="mx-2 mb-2 w-auto">
          <AlertDescription className="flex flex-col gap-2">
            <p>
              {mode === "waiting_for_user"
                ? state?.pause_reason || t("br.pause_banner_title")
                : t("br.ai_waiting_desc")}
            </p>
            <Button
              size="xs"
              variant="success"
              className="self-start"
              onClick={() => void control("release")}
            >
              {t("br.resume_ai")}
            </Button>
          </AlertDescription>
        </Alert>
      )}
      {!active && (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center overflow-auto px-6 py-6">
          <div className="w-full max-w-sm">
            <PanelEmpty
              title={t("br.empty_title")}
              hint={draft ? t("br.draft_hint") : t("br.empty_desc")}
            />
            <form
              className="flex flex-col gap-3"
              onSubmit={(event) => {
                event.preventDefault();
                void launch();
              }}
            >
              <Input
                value={url}
                onChange={(event) => setUrl(event.target.value)}
                aria-label={t("br.url_ph")}
                placeholder="http://localhost:5173"
                disabled={draft || launching}
                spellCheck={false}
              />
              <Button type="submit" disabled={draft || launching}>
                {launching ? t("br.launching") : t("br.launch")}
              </Button>
              <Button type="button" variant="ghost" size="sm" onClick={openSettings}>
                {t("br.open_settings")}
              </Button>
            </form>
          </div>
        </div>
      )}
      <BrowserCanvas
        canvasRef={canvasRef}
        connected={connected}
        hasFrame={hasFrame}
        active={active}
        interactive={interactive}
        width={width}
        height={height}
        viewportMode={viewport}
        hint={view?.lastHint ?? null}
        send={send}
      />
      {active && (
        <div className="shrink-0">
          <div className="flex min-w-0 items-center justify-between gap-2 px-3 py-1 text-2xs text-muted-foreground">
            <span
              className={cn(
                "truncate",
                waiting && "text-warn",
                mode === "agent" && state?.agent_busy && "text-brand",
              )}
            >
              {connected ? stateLabel : t("br.disconnected")}
            </span>
            <span className="shrink-0 tabular-nums" title={t("br.viewport")}>
              {width} × {height}
            </span>
          </div>
          <div className="flex items-center gap-1 px-2 pb-1">
            {(["actions", "console", "network"] as const).map((kind) => {
              const count =
                kind === "actions"
                  ? view?.steps.length
                  : kind === "console"
                    ? state?.console_error_count
                    : state?.network_error_count;
              return (
                <Button
                  key={kind}
                  size="xs"
                  variant={drawer === kind ? "secondary" : "ghost"}
                  aria-pressed={drawer === kind}
                  onClick={() => setDrawer(drawer === kind ? null : kind)}
                >
                  {t(
                    kind === "actions"
                      ? "br.actions_title"
                      : kind === "console"
                        ? "br.console"
                        : "br.network",
                  )}
                  {!!count && (
                    <span className={cn("tabular-nums", kind !== "actions" && "text-destructive")}>
                      {count}
                    </span>
                  )}
                </Button>
              );
            })}
            {drawer && (
              <Button
                size="xs"
                variant="ghost"
                className="ml-auto"
                onClick={() => {
                  if (drawer === "actions") useBrowser.getState().clearSteps(sessionId);
                  else send({ type: "clear_logs" });
                }}
              >
                {t("br.clear")}
              </Button>
            )}
          </div>
          {drawer && (
            <div className="max-h-48 overflow-auto bg-code px-3 py-2 text-xs" aria-live="polite">
              {drawer === "actions" &&
                (view?.steps.length ? (
                  [...view.steps].reverse().map((step) => (
                    <p key={step.id} className="py-1 break-words">
                      {step.label}
                    </p>
                  ))
                ) : (
                  <p className="text-text-tertiary">{t("br.no_actions")}</p>
                ))}
              {drawer === "console" &&
                (view?.console.length ? (
                  view.console.map((entry) => (
                    <p
                      key={entry.id}
                      className={cn(
                        "py-1 font-mono break-words whitespace-pre-wrap",
                        ["error", "assert"].includes(entry.level) && "text-destructive",
                      )}
                    >
                      <span className="text-text-tertiary">[{entry.level}] </span>
                      {entry.text}
                    </p>
                  ))
                ) : (
                  <p className="text-text-tertiary">{t("br.no_logs")}</p>
                ))}
              {drawer === "network" &&
                (view?.network.length ? (
                  view.network.map((entry) => (
                    <div key={entry.id} className="py-1 font-mono break-words">
                      <p>
                        {entry.method} {entry.url}
                      </p>
                      <p className="text-destructive">
                        {entry.status} {entry.error}
                      </p>
                    </div>
                  ))
                ) : (
                  <p className="text-text-tertiary">{t("br.no_network_errors")}</p>
                ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
