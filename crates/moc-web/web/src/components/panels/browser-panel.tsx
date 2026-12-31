// 浏览器工作台：常驻多页签、站点安全与清理、历史补全、下载进度环、文件上传桥、元素拾取、
// AI 伴随光标接管与可筛选/可展开的 Actions/Console/Network 调试抽屉。
import {
  AlertTriangleIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  CameraIcon,
  ChevronRightIcon,
  CrosshairIcon,
  DownloadIcon,
  GlobeIcon,
  HandIcon,
  Loader2Icon,
  LockIcon,
  MoreHorizontalIcon,
  MousePointer2Icon,
  PlusIcon,
  RotateCwIcon,
  SearchIcon,
  ShieldAlertIcon,
  SquareIcon,
  TerminalIcon,
  Trash2Icon,
  UploadIcon,
  XIcon,
} from "lucide-react";
import { type ChangeEvent, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { BrowserSource } from "@/components/chat/personal-browser";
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
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { useT } from "@/lib/i18n";
import { cn, formatBytes } from "@/lib/utils";
import { browserDownloadUrl, uploadSessionFile } from "@/lib/web-api";
import type { BrowserSecurityLevel } from "@/protocol/types";
import { type BrowserNetworkRequestEntry, controlBrowser, useBrowser } from "@/store/browser";
import { useUi } from "@/store/ui";
import { BrowserCanvas, type ViewportMode } from "./browser-canvas";
import { useBrowserStream } from "./use-browser-stream";

export function normalizeBrowserUrl(value: string): string {
  const url = value.trim();
  if (!url) return "about:blank";
  if (/^(localhost|127(?:\.\d+){3}|\[::1\])(?::\d+)?(?:\/|$)/i.test(url)) return `http://${url}`;
  return /^[a-z][a-z\d+.-]*:/i.test(url) ? url : `https://${url}`;
}

function originOfUrl(raw: string): string | null {
  try {
    const parsed = new URL(raw);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") return parsed.origin;
  } catch {
    /* ignore */
  }
  return null;
}

function formatClock(atMs: number): string {
  try {
    const d = new Date(atMs);
    return d.toLocaleTimeString([], {
      hour12: false,
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return "";
  }
}

function savedViewport(): ViewportMode {
  try {
    const value = localStorage.getItem("moc.browser.viewport.v1");
    return value === "fit" || value === "mobile" ? value : "desktop";
  } catch {
    return "desktop";
  }
}

function SecurityIcon({ level }: { level: BrowserSecurityLevel }) {
  switch (level) {
    case "secure":
      return <LockIcon className="size-3.5 text-success" />;
    case "local":
      return <TerminalIcon className="size-3.5 text-muted-foreground" />;
    case "insecure":
      return <AlertTriangleIcon className="size-3.5 text-warn" />;
    case "error":
      return <ShieldAlertIcon className="size-3.5 text-destructive" />;
  }
}

function DownloadRingIcon({ progress, active }: { progress: number; active: boolean }) {
  if (!active) return <DownloadIcon className="size-3.5" />;
  const radius = 6.5;
  const circumference = 2 * Math.PI * radius;
  const dash = circumference * Math.max(0.08, Math.min(1, progress));
  return (
    <span className="relative inline-flex size-4 items-center justify-center">
      <svg className="size-4 -rotate-90" viewBox="0 0 16 16" aria-hidden="true">
        <circle
          cx="8"
          cy="8"
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeOpacity="0.2"
          strokeWidth="1.5"
        />
        <circle
          cx="8"
          cy="8"
          r={radius}
          fill="none"
          stroke="var(--brand)"
          strokeWidth="1.5"
          strokeDasharray={`${dash} ${circumference}`}
          strokeLinecap="round"
        />
      </svg>
      <DownloadIcon className="absolute size-2.5 text-brand" />
    </span>
  );
}

export function BrowserPanel({ sessionId }: { sessionId: string }) {
  return <BrowserPanelContent key={sessionId} sessionId={sessionId} />;
}

function BrowserPanelContent({ sessionId }: { sessionId: string }) {
  const t = useT();
  const view = useBrowser((store) => store.bySession[sessionId]);
  const history = useBrowser((store) => store.history);
  const state = view?.state;
  const active = Boolean(state?.active);
  const mode = state?.control_mode ?? "agent";
  const agentWorking = active && mode === "agent" && Boolean(state?.agent_busy);
  const interactive = active && !agentWorking;
  const waiting = mode === "waiting_for_user" || Boolean(state?.agent_waiting_control);
  const { canvasRef, connected, hasFrame, send } = useBrowserStream(sessionId);

  const [url, setUrl] = useState("");
  const [launching, setLaunching] = useState(false);
  const [viewport, setViewport] = useState<ViewportMode>(savedViewport);
  const [drawer, setDrawer] = useState<"actions" | "console" | "network" | null>(null);
  const [consoleFilter, setConsoleFilter] = useState<"all" | "errors" | "warnings">("all");
  const [networkFilter, setNetworkFilter] = useState<"all" | "errors" | "xhr">("all");
  const [expandedReqId, setExpandedReqId] = useState<number | null>(null);
  const [findOpen, setFindOpen] = useState(false);
  const [urlFocused, setUrlFocused] = useState(false);
  const [historyIdx, setHistoryIdx] = useState(-1);
  const [uploadingChooser, setUploadingChooser] = useState(false);

  const editingUrl = useRef(false);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const draft = sessionId === "draft-session";
  const tabs = state?.tabs ?? [];
  const width = state?.viewport_width || 1280;
  const height = state?.viewport_height || 800;
  const canInput = interactive && connected;
  const security = state?.security ?? "local";
  const origin = originOfUrl(state?.url ?? "");
  const isLoading = Boolean(state?.is_loading);
  const canGoBack = Boolean(state?.can_go_back);
  const canGoForward = Boolean(state?.can_go_forward);
  const downloads = view?.downloads ?? [];
  const inspectMode = Boolean(view?.inspectMode);

  const activeDownloads = downloads.filter((d) => d.state === "in_progress");
  const downloadProgress = useMemo(() => {
    if (activeDownloads.length === 0) return 0;
    const total = activeDownloads.reduce((sum, d) => sum + d.total_bytes, 0);
    const recv = activeDownloads.reduce((sum, d) => sum + d.received_bytes, 0);
    return total > 0 ? recv / total : 0.35;
  }, [activeDownloads]);

  const historyMatches = useMemo(() => {
    if (!urlFocused) return [];
    const needle = url.trim().toLowerCase();
    return history
      .filter((entry) => {
        if (!needle) return true;
        return (
          entry.url.toLowerCase().includes(needle) || entry.title.toLowerCase().includes(needle)
        );
      })
      .slice(0, 6);
  }, [history, url, urlFocused]);

  useEffect(() => {
    if (!editingUrl.current) setUrl(state?.url ?? "");
  }, [state?.url]);

  const control = async (action: "takeover" | "release" | "stop_agent" | "close") => {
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

  const navigateTo = (raw: string) => {
    if (!canInput) return;
    editingUrl.current = false;
    setUrlFocused(false);
    setHistoryIdx(-1);
    const target = normalizeBrowserUrl(raw);
    setUrl(target);
    send({ type: "navigate", url: target });
  };

  const chooseViewport = (value: string) => {
    if (value !== "desktop" && value !== "mobile" && value !== "fit") return;
    setViewport(value);
    try {
      localStorage.setItem("moc.browser.viewport.v1", value);
    } catch {
      /* 存储不可用时本次选择仍生效。 */
    }
    const dpr = Math.min(2, typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1);
    if (value === "desktop")
      send({ type: "set_viewport", width: 1280, height: 800, mobile: false, dpr });
    if (value === "mobile")
      send({ type: "set_viewport", width: 390, height: 844, mobile: true, dpr });
  };

  const handleFileChooserFiles = async (event: ChangeEvent<HTMLInputElement>) => {
    const chooser = view?.pendingFileChooser;
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    if (!chooser) return;
    if (files.length === 0) {
      send({ type: "file_chooser_response", chooser_id: chooser.chooser_id, paths: [] });
      useBrowser.getState().setPendingFileChooser(sessionId, null);
      return;
    }
    setUploadingChooser(true);
    try {
      const uploadedPaths: string[] = [];
      for (const file of files) {
        const res = await uploadSessionFile(sessionId, file);
        uploadedPaths.push(res.path);
      }
      send({
        type: "file_chooser_response",
        chooser_id: chooser.chooser_id,
        paths: uploadedPaths,
      });
      useBrowser.getState().setPendingFileChooser(sessionId, null);
    } catch (error) {
      toast.error(String(error));
    } finally {
      setUploadingChooser(false);
    }
  };

  const toggleInspect = () => {
    const next = !inspectMode;
    useBrowser.getState().setInspectMode(sessionId, next);
    if (!next) send({ type: "inspect", action: "exit" });
  };

  const openSettings = () => useUi.getState().set({ settings: { open: true, section: "browser" } });

  const stateLabel = waiting
    ? t("br.ai_waiting")
    : mode === "human"
      ? t("br.mode_human")
      : agentWorking
        ? t("br.mode_agent")
        : t("br.mode_idle");

  const filteredConsole = useMemo(() => {
    const all = view?.console ?? [];
    if (consoleFilter === "errors") {
      return all.filter((e) => ["error", "assert"].includes(e.level));
    }
    if (consoleFilter === "warnings") {
      return all.filter((e) => ["warn", "warning", "error", "assert"].includes(e.level));
    }
    return all;
  }, [view?.console, consoleFilter]);

  const networkItems: (BrowserNetworkRequestEntry & { id: number })[] = useMemo(() => {
    const reqs = view?.requests ?? [];
    if (reqs.length > 0) {
      if (networkFilter === "errors") return reqs.filter((r) => !r.ok);
      if (networkFilter === "xhr") {
        return reqs.filter((r) => /^(xhr|fetch)$/i.test(r.resource_type));
      }
      return reqs;
    }
    // 兼容仅收到 network_error 的降级情形
    return (view?.network ?? []).map((n) => ({
      id: n.id,
      request_id: String(n.id),
      url: n.url,
      method: n.method,
      resource_type: "Other",
      status: n.status,
      ok: false,
      error: n.error,
      duration_ms: null,
      request_headers: [],
      response_headers: [],
      at_ms: n.at_ms,
    }));
  }, [view?.requests, view?.network, networkFilter]);

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col bg-background">
      <BrowserSource sessionId={sessionId} />
      {/* 隐藏文件选择桥（响应受拦截的网页 <input type="file">） */}
      <input
        ref={fileInputRef}
        type="file"
        className="hidden"
        multiple={Boolean(view?.pendingFileChooser?.multiple)}
        onChange={(event) => void handleFileChooserFiles(event)}
      />

      {active && (
        <>
          {/* 常驻紧凑多页签条（始终展示，支持 Favicon、加载态、AI 归属点与快捷新建） */}
          <nav
            className="flex shrink-0 items-center gap-1 overflow-x-auto px-2 pt-1.5 pb-0.5"
            aria-label={t("br.tabs")}
          >
            {tabs.map((tab) => (
              <div
                key={tab.id}
                className={cn(
                  "flex max-w-48 min-w-24 shrink-0 items-center gap-0.5 rounded-lg px-0.5 transition-colors",
                  tab.active ? "bg-accent" : "hover:bg-surface-hover",
                )}
              >
                <Button
                  size="xs"
                  variant="ghost"
                  className="min-w-0 flex-1 justify-start gap-1.5 px-1.5 hover:bg-transparent"
                  aria-pressed={tab.active}
                  disabled={!canInput}
                  title={tab.url}
                  onClick={() => send({ type: "tab", action: "switch", target_id: tab.id })}
                >
                  {tab.active && agentWorking ? (
                    <MousePointer2Icon className="size-3 shrink-0 fill-current text-brand" />
                  ) : tab.is_loading ? (
                    <Loader2Icon className="size-3 shrink-0 text-brand motion-safe:animate-spin" />
                  ) : tab.favicon ? (
                    <img
                      src={tab.favicon}
                      alt=""
                      className="size-3 shrink-0 rounded-xs object-contain"
                      onError={(event) => {
                        event.currentTarget.style.display = "none";
                      }}
                    />
                  ) : (
                    <GlobeIcon className="size-3 shrink-0 text-text-tertiary" />
                  )}
                  <span className="truncate text-xs">
                    {tab.title || tab.url || t("br.new_tab")}
                  </span>
                  {tab.owner === "agent" && tabs.length > 1 && (
                    <span
                      className="size-1.5 shrink-0 rounded-full bg-brand/70"
                      title={t("br.tab_owner_agent")}
                    />
                  )}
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

          {/* 浏览器导航栏 + 站点安全 + 历史补全 + 快捷操作 */}
          <div className="relative flex h-10 shrink-0 items-center gap-1 px-2">
            <IconButton
              label={t("br.back")}
              disabled={!canInput || !canGoBack}
              onClick={() => send({ type: "history", action: "back" })}
            >
              <ArrowLeftIcon className="size-3.5" />
            </IconButton>
            <IconButton
              label={t("br.forward")}
              disabled={!canInput || !canGoForward}
              onClick={() => send({ type: "history", action: "forward" })}
            >
              <ArrowRightIcon className="size-3.5" />
            </IconButton>
            <IconButton
              label={isLoading ? t("br.stop_loading") : t("br.reload")}
              disabled={!canInput}
              onClick={() => send({ type: "history", action: isLoading ? "stop" : "reload" })}
            >
              {isLoading ? <XIcon className="size-3.5" /> : <RotateCwIcon className="size-3.5" />}
            </IconButton>

            {/* 地址栏组合容器：左侧安全锁 Popover + URL 输入 + 历史补全下拉 */}
            <div className="relative flex min-w-0 flex-1 items-center rounded-lg bg-secondary/75 pl-1">
              <Popover>
                <PopoverTrigger asChild>
                  <button
                    type="button"
                    aria-label={t("br.site_info")}
                    className="flex size-6 shrink-0 items-center justify-center rounded-md hover:bg-accent"
                  >
                    <SecurityIcon level={security} />
                  </button>
                </PopoverTrigger>
                <PopoverContent
                  align="start"
                  className="w-64 rounded-xl border-0 bg-popover p-3 shadow-[var(--elevation-popover)]"
                >
                  <div className="flex flex-col gap-2">
                    <div className="flex items-center gap-2 text-xs font-medium text-foreground">
                      <SecurityIcon level={security} />
                      <span>
                        {security === "secure"
                          ? t("br.security_secure")
                          : security === "local"
                            ? t("br.security_local")
                            : security === "insecure"
                              ? t("br.security_insecure")
                              : t("br.security_error")}
                      </span>
                    </div>
                    {origin && (
                      <p className="truncate font-mono text-2xs text-muted-foreground">{origin}</p>
                    )}
                    {origin && (
                      <Button
                        size="xs"
                        variant="secondary"
                        disabled={!canInput}
                        className="mt-1 w-full justify-start"
                        onClick={() => send({ type: "clear_site_data", origin })}
                      >
                        <Trash2Icon className="size-3" />
                        {t("br.clear_site_data")}
                      </Button>
                    )}
                  </div>
                </PopoverContent>
              </Popover>

              <Input
                value={url}
                aria-label={t("br.url_ph")}
                readOnly={!canInput}
                onChange={(event) => {
                  setUrl(event.target.value);
                  setHistoryIdx(-1);
                }}
                onFocus={(event) => {
                  editingUrl.current = true;
                  setUrlFocused(true);
                  event.currentTarget.select();
                }}
                onBlur={() => {
                  editingUrl.current = false;
                  // 延迟关闭，确保点击补全项先触发 mousedown/click
                  setTimeout(() => setUrlFocused(false), 120);
                }}
                onKeyDown={(event) => {
                  if (event.key === "ArrowDown" && historyMatches.length > 0) {
                    event.preventDefault();
                    setHistoryIdx((idx) => (idx + 1) % historyMatches.length);
                    return;
                  }
                  if (event.key === "ArrowUp" && historyMatches.length > 0) {
                    event.preventDefault();
                    setHistoryIdx((idx) => (idx <= 0 ? historyMatches.length - 1 : idx - 1));
                    return;
                  }
                  if (event.key === "Enter" && !event.nativeEvent.isComposing) {
                    const picked = historyIdx >= 0 ? historyMatches[historyIdx] : null;
                    navigateTo(picked ? picked.url : url);
                  }
                  if (event.key === "Escape") {
                    setUrl(state?.url ?? "");
                    setUrlFocused(false);
                    event.currentTarget.blur();
                  }
                }}
                spellCheck={false}
                className="h-7 min-w-0 flex-1 bg-transparent px-1.5 font-mono text-xs"
              />

              {/* URL 历史自动补全浮层 */}
              {urlFocused && canInput && historyMatches.length > 0 && (
                <div className="absolute top-8 right-0 left-0 z-30 flex flex-col rounded-xl bg-popover p-1 shadow-[var(--elevation-popover)]">
                  {historyMatches.map((entry, idx) => (
                    <button
                      key={entry.url}
                      type="button"
                      onMouseDown={(event) => {
                        event.preventDefault();
                        navigateTo(entry.url);
                      }}
                      className={cn(
                        "flex flex-col rounded-lg px-2 py-1.5 text-left transition-colors",
                        idx === historyIdx ? "bg-accent" : "hover:bg-surface-hover",
                      )}
                    >
                      <span className="truncate text-xs text-foreground">{entry.title}</span>
                      <span className="truncate font-mono text-2xs text-text-tertiary">
                        {entry.url}
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </div>

            {/* Downloads 环形进度指示与列表 */}
            <Popover>
              <PopoverTrigger asChild>
                <Button
                  size="icon-xs"
                  variant="ghost"
                  aria-label={t("br.downloads")}
                  className={cn(downloads.length > 0 && "text-foreground")}
                >
                  <DownloadRingIcon
                    progress={downloadProgress}
                    active={activeDownloads.length > 0}
                  />
                </Button>
              </PopoverTrigger>
              <PopoverContent
                align="end"
                className="w-72 rounded-xl border-0 bg-popover p-2.5 shadow-[var(--elevation-popover)]"
              >
                <div className="mb-1.5 flex items-center justify-between px-1">
                  <span className="text-xs font-medium text-foreground">{t("br.downloads")}</span>
                  <span className="text-2xs text-text-tertiary tabular-nums">
                    {downloads.length}
                  </span>
                </div>
                {downloads.length === 0 ? (
                  <p className="px-1 py-3 text-center text-xs text-text-tertiary">
                    {t("br.no_downloads")}
                  </p>
                ) : (
                  <div className="flex max-h-60 flex-col gap-1 overflow-auto">
                    {downloads.map((d) => {
                      const pct =
                        d.total_bytes > 0
                          ? Math.min(100, Math.round((d.received_bytes / d.total_bytes) * 100))
                          : 0;
                      return (
                        <div
                          key={d.id}
                          className="flex flex-col gap-1 rounded-lg bg-secondary/50 px-2 py-1.5"
                        >
                          <div className="flex items-center justify-between gap-2">
                            <span className="truncate text-xs font-medium text-foreground">
                              {d.filename}
                            </span>
                            {d.state === "completed" && (
                              <a
                                href={browserDownloadUrl(sessionId, d.id)}
                                download={d.filename}
                                className="shrink-0 text-2xs text-brand hover:underline"
                              >
                                {t("br.download_save")}
                              </a>
                            )}
                          </div>
                          {d.state === "in_progress" && (
                            <div className="h-1 w-full overflow-hidden rounded-full bg-accent">
                              <div
                                className="h-full bg-brand transition-all"
                                style={{ width: `${Math.max(8, pct)}%` }}
                              />
                            </div>
                          )}
                          <div className="flex items-center justify-between text-2xs text-text-tertiary tabular-nums">
                            <span>
                              {d.state === "blocked"
                                ? d.error || t("br.download_blocked")
                                : d.state === "cancelled"
                                  ? t("br.download_cancelled")
                                  : d.total_bytes > 0
                                    ? `${formatBytes(d.received_bytes)} / ${formatBytes(d.total_bytes)}`
                                    : formatBytes(d.received_bytes)}
                            </span>
                            <span>{formatClock(d.at_ms)}</span>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </PopoverContent>
            </Popover>

            {/* Inspect 元素拾取按钮 */}
            <IconButton
              label={t("br.inspect")}
              disabled={!connected || !hasFrame}
              className={cn(inspectMode && "bg-accent text-brand")}
              onClick={toggleInspect}
            >
              <CrosshairIcon className="size-3.5" />
            </IconButton>

            {/* 一键添加当前画面截图到聊天草稿 */}
            <IconButton
              label={t("br.add_screenshot")}
              disabled={!connected || !hasFrame}
              onClick={() => send({ type: "capture_screenshot" })}
            >
              <CameraIcon className="size-3.5" />
            </IconButton>

            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button size="icon-xs" variant="ghost" aria-label={t("br.more")}>
                  <MoreHorizontalIcon />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuGroup>
                  {mode === "agent" && !agentWorking && !waiting && (
                    <DropdownMenuItem disabled={draft} onSelect={() => void control("takeover")}>
                      <HandIcon className="size-3.5" />
                      {t("br.keep_manual")}
                    </DropdownMenuItem>
                  )}
                  <DropdownMenuItem
                    disabled={!canInput}
                    onSelect={() => setFindOpen((prev) => !prev)}
                  >
                    <SearchIcon className="size-3.5" />
                    {t("br.find")}
                  </DropdownMenuItem>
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
                  {state?.agent_busy && (
                    <DropdownMenuItem
                      variant="destructive"
                      onSelect={() => void control("stop_agent")}
                    >
                      <SquareIcon className="size-3.5" />
                      {t("br.stop_agent")}
                    </DropdownMenuItem>
                  )}
                  <DropdownMenuItem onSelect={openSettings}>
                    {t("br.open_settings")}
                  </DropdownMenuItem>
                  <DropdownMenuItem variant="destructive" onSelect={() => void control("close")}>
                    {t("br.close")}
                  </DropdownMenuItem>
                </DropdownMenuGroup>
              </DropdownMenuContent>
            </DropdownMenu>

            {/* 地址栏底部 2px 柔滑加载进度条 */}
            {isLoading && (
              <div className="pointer-events-none absolute right-0 bottom-0 left-0 h-0.5 overflow-hidden bg-brand/15">
                <div className="moc-browser-loading-bar h-full w-2/5 bg-brand" />
              </div>
            )}
          </div>
        </>
      )}

      {/* 人工介入等待横幅 */}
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
              className="self-start rounded-full px-2.5"
              onClick={() => void control("release")}
            >
              {t("br.resume_ai")}
            </Button>
          </AlertDescription>
        </Alert>
      )}

      {/* 网页请求选择文件提示条（FileChooser 上传桥） */}
      {active && view?.pendingFileChooser && (
        <div className="mx-2 mb-2 flex items-center justify-between gap-2 rounded-lg bg-secondary px-3 py-2 text-xs">
          <span className="truncate text-foreground">{t("br.file_chooser_prompt")}</span>
          <div className="flex shrink-0 items-center gap-1.5">
            <Button
              size="xs"
              variant="default"
              disabled={uploadingChooser}
              onClick={() => fileInputRef.current?.click()}
            >
              <UploadIcon className="size-3" />
              {uploadingChooser ? t("br.uploading") : t("br.choose_files")}
            </Button>
            <Button
              size="xs"
              variant="ghost"
              disabled={uploadingChooser}
              onClick={() => {
                send({
                  type: "file_chooser_response",
                  chooser_id: view.pendingFileChooser?.chooser_id,
                  paths: [],
                });
                useBrowser.getState().setPendingFileChooser(sessionId, null);
              }}
            >
              {t("common.cancel")}
            </Button>
          </div>
        </div>
      )}

      {/* 未启动空态 */}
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

      {/* 核心画布舞台 */}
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
        cssCursor={view?.cssCursor ?? "default"}
        agentBusy={agentWorking}
        cursorState={state?.cursor_state ?? "idle"}
        lastActionLabel={state?.last_action_label ?? null}
        pageTheme={state?.page_theme ?? "light"}
        clickSeq={state?.click_seq ?? 0}
        scrollDirection={state?.scroll_direction ?? null}
        stepStartedAtMs={state?.step_started_at_ms ?? null}
        loadError={state?.load_error ?? null}
        pendingDialog={view?.pendingDialog ?? null}
        contextMenu={view?.contextMenu ?? null}
        findOpen={findOpen}
        findResult={view?.findResult ?? null}
        inspectMode={inspectMode}
        inspectHover={view?.inspectHover ?? null}
        onCloseContextMenu={() => useBrowser.getState().setContextMenu(sessionId, null)}
        onOpenFind={() => setFindOpen(true)}
        onCloseFind={() => setFindOpen(false)}
        onExitInspect={() => {
          useBrowser.getState().setInspectMode(sessionId, false);
          send({ type: "inspect", action: "exit" });
        }}
        onTakeover={() => void control("takeover")}
        onStopAgent={() => void control("stop_agent")}
        onRespondDialog={(id, accept, promptText) => {
          send({ type: "dialog_response", id, accept, prompt_text: promptText });
          useBrowser.getState().setPendingDialog(sessionId, null);
        }}
      />

      {/* 底部状态条 + 可筛选/可展开调试抽屉 */}
      {active && (
        <div className="shrink-0">
          <div className="flex min-w-0 items-center justify-between gap-2 px-3 py-1 text-2xs text-muted-foreground">
            <span className={cn("truncate", waiting && "text-warn", agentWorking && "text-brand")}>
              {connected ? stateLabel : t("br.disconnected")}
            </span>
            {mode === "human" && !waiting && (
              <Button
                size="xs"
                variant="success"
                className="rounded-full px-2.5"
                disabled={draft}
                onClick={() => void control("release")}
              >
                {t("br.return_ai")}
              </Button>
            )}
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  disabled={!canInput}
                  title={t("br.viewport")}
                  className="shrink-0 rounded px-1 py-0.5 tabular-nums hover:bg-surface-hover disabled:opacity-60"
                >
                  {width} × {height}
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuLabel>{t("br.viewport")}</DropdownMenuLabel>
                <DropdownMenuRadioGroup value={viewport} onValueChange={chooseViewport}>
                  <DropdownMenuRadioItem value="desktop">
                    {t("br.viewport_desktop")}
                  </DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="mobile">
                    {t("br.viewport_mobile")}
                  </DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="fit">{t("br.viewport_fit")}</DropdownMenuRadioItem>
                </DropdownMenuRadioGroup>
              </DropdownMenuContent>
            </DropdownMenu>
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

            {drawer === "console" && (
              <div className="ml-2 flex items-center gap-0.5">
                {(["all", "warnings", "errors"] as const).map((f) => (
                  <Button
                    key={f}
                    size="xs"
                    variant={consoleFilter === f ? "secondary" : "ghost"}
                    className="h-5 px-1.5 text-2xs"
                    onClick={() => setConsoleFilter(f)}
                  >
                    {f === "all" ? "All" : f === "warnings" ? "Warn+" : "Errors"}
                  </Button>
                ))}
              </div>
            )}

            {drawer === "network" && (
              <div className="ml-2 flex items-center gap-0.5">
                {(["all", "errors", "xhr"] as const).map((f) => (
                  <Button
                    key={f}
                    size="xs"
                    variant={networkFilter === f ? "secondary" : "ghost"}
                    className="h-5 px-1.5 text-2xs"
                    onClick={() => setNetworkFilter(f)}
                  >
                    {f === "all" ? "All" : f === "errors" ? "Errors" : "Fetch/XHR"}
                  </Button>
                ))}
              </div>
            )}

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
            <div className="max-h-56 overflow-auto bg-code px-3 py-2 text-xs" aria-live="polite">
              {drawer === "actions" &&
                (view?.steps.length ? (
                  [...view.steps].reverse().map((step) => (
                    <div key={step.id} className="flex items-baseline justify-between gap-2 py-1">
                      <span className="min-w-0 break-words text-foreground">{step.label}</span>
                      <span className="shrink-0 font-mono text-2xs text-text-tertiary tabular-nums">
                        {formatClock(step.timestamp_ms)}
                      </span>
                    </div>
                  ))
                ) : (
                  <p className="text-text-tertiary">{t("br.no_actions")}</p>
                ))}

              {drawer === "console" &&
                (filteredConsole.length ? (
                  filteredConsole.map((entry) => (
                    <div
                      key={entry.id}
                      className={cn(
                        "flex items-baseline justify-between gap-2 py-1 font-mono",
                        ["error", "assert"].includes(entry.level) && "text-destructive",
                        ["warn", "warning"].includes(entry.level) && "text-warn",
                      )}
                    >
                      <p className="min-w-0 break-words whitespace-pre-wrap">
                        <span className="text-text-tertiary">[{entry.level}] </span>
                        {entry.text}
                      </p>
                      <span className="shrink-0 text-2xs text-text-tertiary tabular-nums">
                        {formatClock(entry.at_ms)}
                      </span>
                    </div>
                  ))
                ) : (
                  <p className="text-text-tertiary">{t("br.no_logs")}</p>
                ))}

              {drawer === "network" &&
                (networkItems.length ? (
                  [...networkItems].reverse().map((entry) => {
                    const expanded = expandedReqId === entry.id;
                    const hasDetails =
                      entry.request_headers.length > 0 ||
                      entry.response_headers.length > 0 ||
                      Boolean(entry.error);
                    return (
                      <div key={entry.id} className="py-1 font-mono">
                        <button
                          type="button"
                          onClick={() => hasDetails && setExpandedReqId(expanded ? null : entry.id)}
                          className="flex w-full items-center gap-1.5 text-left hover:bg-surface-hover"
                        >
                          <ChevronRightIcon
                            className={cn(
                              "size-3 shrink-0 text-text-tertiary transition-transform",
                              !hasDetails && "opacity-0",
                              expanded && "rotate-90",
                            )}
                          />
                          <span
                            className={cn(
                              "w-9 shrink-0 tabular-nums",
                              !entry.ok ? "text-destructive" : "text-success",
                            )}
                          >
                            {entry.status ?? "ERR"}
                          </span>
                          <span className="w-10 shrink-0 text-text-tertiary">{entry.method}</span>
                          <span className="min-w-0 flex-1 truncate text-foreground">
                            {entry.url}
                          </span>
                          {entry.duration_ms != null && (
                            <span className="shrink-0 text-2xs text-text-tertiary tabular-nums">
                              {entry.duration_ms}ms
                            </span>
                          )}
                        </button>
                        {expanded && (
                          <div className="mt-1 ml-5 flex flex-col gap-1 rounded-md bg-background/70 p-2 text-2xs">
                            {entry.error && <p className="text-destructive">{entry.error}</p>}
                            {entry.request_headers.length > 0 && (
                              <div>
                                <p className="font-medium text-text-tertiary">Request headers</p>
                                {entry.request_headers.map(([k, v]) => (
                                  <p key={k} className="break-all text-muted-foreground">
                                    {k}: {v}
                                  </p>
                                ))}
                              </div>
                            )}
                            {entry.response_headers.length > 0 && (
                              <div>
                                <p className="font-medium text-text-tertiary">Response headers</p>
                                {entry.response_headers.map(([k, v]) => (
                                  <p key={k} className="break-all text-muted-foreground">
                                    {k}: {v}
                                  </p>
                                ))}
                              </div>
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })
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
