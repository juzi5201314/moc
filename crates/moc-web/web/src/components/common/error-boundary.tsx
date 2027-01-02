// 分层 React 错误边界与分块重试原语：隔离根外壳、懒加载路由、弹窗、面板、标签页与内联产物故障。
// 遵循 DESIGN.md 低对比灰阶与无框按钮规范，不暴露原始堆栈，按 resetKeys 自动恢复。

import { AlertTriangleIcon, RefreshCwIcon, RotateCcwIcon } from "lucide-react";
import {
  Component,
  type ComponentProps,
  type ComponentType,
  createContext,
  createElement,
  type ErrorInfo,
  type LazyExoticComponent,
  lazy,
  type ReactNode,
  useContext,
} from "react";
import { MocLogo, MocWordmark } from "@/components/common/moc-logo";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { type MsgKey, useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";

const CHUNK_ERROR_PATTERNS = [
  /Failed to fetch dynamically imported module/i,
  /Importing a module script failed/i,
  /error loading dynamically imported module/i,
  /Loading chunk [\w-]+ failed/i,
  /Loading CSS chunk [\w-]+ failed/i,
  /Unable to preload CSS/i,
];

const FALLBACK_COPY: Partial<Record<MsgKey, string>> = {
  "common.retry": "Retry",
  "common.close": "Close",
  "eb.reload": "Reload",
  "eb.reload_page": "Reload page",
  "eb.root_title": "Something went wrong",
  "eb.root_desc":
    "The application encountered an unexpected error. Reload the page to restore your workspace.",
  "eb.chunk_title": "App updated or failed to load",
  "eb.chunk_desc":
    "A required module could not be loaded. Retry or reload the page to get the latest version.",
  "eb.panel_title": "This view couldn't be rendered",
  "eb.panel_desc": "The error is isolated to this area. The rest of your workspace remains usable.",
  "eb.modal_title": "Couldn't open dialog",
  "eb.inline_failed": "Failed to render this block",
  "eb.inline_chunk_failed": "Failed to load this block",
};

/** 字典未就绪时（如启动期 i18n 加载失败）回落到简洁英文，避免暴露原始键名。 */
function useSafeT() {
  const t = useT();
  return (key: MsgKey): string => {
    const value = t(key);
    return value === key ? (FALLBACK_COPY[key] ?? value) : value;
  };
}

/** 判断异常是否源于动态导入分块或样式预加载失败（常见于后端升级后的旧哈希资源）。 */
export function isChunkLoadError(error: unknown): boolean {
  if (!error) return false;
  if (typeof error === "object" && "name" in error && error.name === "ChunkLoadError") {
    return true;
  }
  const message =
    error instanceof Error ? error.message : typeof error === "string" ? error : String(error);
  return CHUNK_ERROR_PATTERNS.some((pattern) => pattern.test(message));
}

/** 提取单行可读诊断摘要，剥离堆栈与多行噪声。 */
export function diagnosticSummary(error: unknown): string | null {
  const raw =
    error instanceof Error
      ? error.message
      : typeof error === "string"
        ? error
        : String(error ?? "");
  const firstLine = raw.split(/\r?\n/, 1)[0]?.trim() ?? "";
  if (!firstLine) return null;
  return firstLine.length > 160 ? `${firstLine.slice(0, 159)}…` : firstLine;
}

const ErrorRetryContext = createContext(0);

/** 可重试的 React.lazy 包装：仅在所属 ErrorBoundary 触发 Retry 时重建 lazy 实例，避免过早重复拉取。 */
// biome-ignore lint/suspicious/noExplicitAny: 与 React.lazy 的组件泛型签名保持一致
export function lazyRetry<T extends ComponentType<any>>(
  load: () => Promise<{ default: T }>,
): ComponentType<ComponentProps<T>> {
  let cachedVersion = -1;
  let cachedLazy: LazyExoticComponent<T> | null = null;
  // biome-ignore lint/correctness/noComponentHookFactories: 工厂专用于模块顶层声明懒加载组件，与 React.lazy 用法一致
  const RetryableLazy: ComponentType<ComponentProps<T>> = (props) => {
    const retryVersion = useContext(ErrorRetryContext);
    if (!cachedLazy || cachedVersion !== retryVersion) {
      cachedVersion = retryVersion;
      cachedLazy = lazy(load);
    }
    return createElement(cachedLazy, props);
  };
  return RetryableLazy;
}

function reloadPage(): void {
  window.location.reload();
}

function keysChanged(
  prev: readonly unknown[] | undefined,
  next: readonly unknown[] | undefined,
): boolean {
  if (prev === next) return false;
  if (!prev || !next || prev.length !== next.length) return true;
  for (let i = 0; i < prev.length; i += 1) {
    if (!Object.is(prev[i], next[i])) return true;
  }
  return false;
}

export type ErrorBoundaryVariant = "page" | "panel" | "modal" | "inline";

export type ErrorFallbackPanelProps = {
  chunk?: boolean;
  summary?: string | null;
  onRetry?: () => void;
  onReload?: () => void;
  onClose?: () => void;
  className?: string;
};

/** 面板与分块加载降级视图：供 ErrorBoundary 与 SettingsContent 共用，保持一致文案与恢复操作。 */
export function ErrorFallbackPanel({
  chunk = false,
  summary,
  onRetry,
  onReload = reloadPage,
  onClose,
  className,
}: ErrorFallbackPanelProps) {
  const t = useSafeT();
  return (
    <div
      role="alert"
      className={cn(
        "flex h-full min-h-0 w-full flex-1 flex-col items-center justify-center p-6 text-center",
        className,
      )}
    >
      <div className="flex max-w-sm flex-col items-center gap-3">
        <div className="flex size-9 items-center justify-center rounded-xl bg-destructive/10 text-destructive">
          <AlertTriangleIcon aria-hidden="true" className="size-4" />
        </div>
        <div className="flex flex-col gap-1">
          <p className="text-sm font-medium text-foreground">
            {t(chunk ? "eb.chunk_title" : "eb.panel_title")}
          </p>
          <p className="text-ui text-muted-foreground">
            {t(chunk ? "eb.chunk_desc" : "eb.panel_desc")}
          </p>
          {summary && <p className="mt-1 truncate text-xs text-text-tertiary">{summary}</p>}
        </div>
        <div className="mt-1 flex flex-wrap items-center justify-center gap-2">
          {chunk && (
            <Button type="button" size="sm" variant="default" onClick={onReload}>
              <RefreshCwIcon aria-hidden="true" className="size-3.5" />
              {t("eb.reload")}
            </Button>
          )}
          {onRetry && (
            <Button
              type="button"
              size="sm"
              variant={chunk ? "secondary" : "default"}
              onClick={onRetry}
            >
              <RotateCcwIcon aria-hidden="true" className="size-3.5" />
              {t("common.retry")}
            </Button>
          )}
          {onClose && (
            <Button type="button" size="sm" variant="ghost" onClick={onClose}>
              {t("common.close")}
            </Button>
          )}
        </div>
      </div>
    </div>
  );
}

function PageFallback({
  chunk,
  summary,
  allowRetry,
  onRetry,
  onReload,
  className,
}: {
  chunk: boolean;
  summary: string | null;
  allowRetry: boolean;
  onRetry: () => void;
  onReload: () => void;
  className?: string;
}) {
  const t = useSafeT();
  return (
    <main
      role="alert"
      className={cn(
        "flex h-dvh w-screen flex-col items-center justify-center overflow-y-auto bg-chrome p-4",
        className,
      )}
    >
      <Card className="my-auto w-full max-w-md">
        <CardHeader className="gap-3">
          <CardTitle className="flex items-center gap-2">
            <MocLogo />
            <MocWordmark label="moc" />
          </CardTitle>
          <div className="flex flex-col gap-1">
            <h1 className="text-title font-medium text-foreground">
              {t(chunk ? "eb.chunk_title" : "eb.root_title")}
            </h1>
            <CardDescription>{t(chunk ? "eb.chunk_desc" : "eb.root_desc")}</CardDescription>
          </div>
        </CardHeader>
        {summary && (
          <CardContent className="pt-0">
            <p className="truncate rounded-lg bg-code px-3 py-2 text-xs text-text-tertiary">
              {summary}
            </p>
          </CardContent>
        )}
        <CardFooter className="flex items-center gap-2">
          <Button type="button" variant="default" onClick={onReload}>
            <RefreshCwIcon aria-hidden="true" className="size-3.5" />
            {t("eb.reload_page")}
          </Button>
          {allowRetry && (
            <Button type="button" variant="secondary" onClick={onRetry}>
              <RotateCcwIcon aria-hidden="true" className="size-3.5" />
              {t("common.retry")}
            </Button>
          )}
        </CardFooter>
      </Card>
    </main>
  );
}

function ModalFallback({
  active,
  chunk,
  summary,
  onRetry,
  onReload,
  onClose,
}: {
  active: boolean;
  chunk: boolean;
  summary: string | null;
  onRetry: () => void;
  onReload: () => void;
  onClose: () => void;
}) {
  const t = useSafeT();
  return (
    <Dialog
      open={active}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <AlertTriangleIcon aria-hidden="true" className="size-4 shrink-0 text-destructive" />
            <span>{t(chunk ? "eb.chunk_title" : "eb.modal_title")}</span>
          </DialogTitle>
          <DialogDescription>{t(chunk ? "eb.chunk_desc" : "eb.panel_desc")}</DialogDescription>
        </DialogHeader>
        {summary && (
          <p className="truncate rounded-lg bg-code px-3 py-2 text-xs text-text-tertiary">
            {summary}
          </p>
        )}
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={onClose}>
            {t("common.close")}
          </Button>
          <Button type="button" variant="secondary" onClick={onRetry}>
            <RotateCcwIcon aria-hidden="true" className="size-3.5" />
            {t("common.retry")}
          </Button>
          {chunk && (
            <Button type="button" variant="default" onClick={onReload}>
              <RefreshCwIcon aria-hidden="true" className="size-3.5" />
              {t("eb.reload")}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function InlineFallback({
  chunk,
  summary,
  onRetry,
  onReload,
  className,
}: {
  chunk: boolean;
  summary: string | null;
  onRetry: () => void;
  onReload: () => void;
  className?: string;
}) {
  const t = useSafeT();
  return (
    <div
      role="alert"
      className={cn(
        "my-2 flex items-center justify-between gap-3 rounded-xl bg-code px-3 py-2.5 ring-1 ring-inset ring-border-subtle",
        className,
      )}
    >
      <div className="flex min-w-0 flex-1 items-center gap-2">
        <AlertTriangleIcon aria-hidden="true" className="size-3.5 shrink-0 text-destructive" />
        <div className="min-w-0 flex-1">
          <p className="text-xs font-medium text-foreground">
            {t(chunk ? "eb.inline_chunk_failed" : "eb.inline_failed")}
          </p>
          {summary && <p className="truncate text-2xs text-text-tertiary">{summary}</p>}
        </div>
      </div>
      <div className="flex shrink-0 items-center gap-1">
        {chunk && (
          <Button type="button" size="xs" variant="secondary" onClick={onReload}>
            <RefreshCwIcon aria-hidden="true" />
            {t("eb.reload")}
          </Button>
        )}
        <Button type="button" size="xs" variant="secondary" onClick={onRetry}>
          <RotateCcwIcon aria-hidden="true" />
          {t("common.retry")}
        </Button>
      </div>
    </div>
  );
}

export type ErrorBoundaryProps = {
  children: ReactNode;
  variant?: ErrorBoundaryVariant;
  scope?: string;
  resetKeys?: readonly unknown[];
  /** modal 变体用于同步 Dialog 的开关态。 */
  active?: boolean;
  /** page 变体是否同时显示 Retry 按钮（根外壳仅需 Reload page，懒加载路由可重试）。 */
  allowRetry?: boolean;
  onClose?: () => void;
  onReset?: () => void;
  onReload?: () => void;
  className?: string;
};

type ErrorBoundaryState = {
  error: unknown;
  retryVersion: number;
  prevResetKeys?: readonly unknown[];
};

export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = {
    error: null,
    retryVersion: 0,
    prevResetKeys: this.props.resetKeys,
  };

  static getDerivedStateFromError(error: unknown): Partial<ErrorBoundaryState> {
    return { error };
  }

  static getDerivedStateFromProps(
    props: ErrorBoundaryProps,
    state: ErrorBoundaryState,
  ): Partial<ErrorBoundaryState> | null {
    if (!keysChanged(state.prevResetKeys, props.resetKeys)) {
      return null;
    }
    return {
      error: state.error !== null ? null : state.error,
      retryVersion: state.error !== null ? state.retryVersion + 1 : state.retryVersion,
      prevResetKeys: props.resetKeys,
    };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    const scope = this.props.scope ?? this.props.variant ?? "unknown";
    console.error(`[ErrorBoundary:${scope}]`, error, info.componentStack);
  }

  private handleReset = (): void => {
    this.setState((prev) => ({ error: null, retryVersion: prev.retryVersion + 1 }));
    this.props.onReset?.();
  };

  private handleReload = (): void => {
    if (this.props.onReload) {
      this.props.onReload();
    } else {
      reloadPage();
    }
  };

  private handleModalClose = (): void => {
    if (this.props.onClose) {
      this.props.onClose();
    } else {
      this.handleReset();
    }
  };

  render(): ReactNode {
    const { error, retryVersion } = this.state;
    if (error === null) {
      return (
        <ErrorRetryContext.Provider value={retryVersion}>
          {this.props.children}
        </ErrorRetryContext.Provider>
      );
    }

    const variant = this.props.variant ?? "panel";
    const chunk = isChunkLoadError(error);
    const summary = diagnosticSummary(error);

    switch (variant) {
      case "page":
        return (
          <PageFallback
            chunk={chunk}
            summary={summary}
            allowRetry={this.props.allowRetry ?? true}
            onRetry={this.handleReset}
            onReload={this.handleReload}
            className={this.props.className}
          />
        );
      case "modal":
        return (
          <ModalFallback
            active={this.props.active ?? true}
            chunk={chunk}
            summary={summary}
            onRetry={this.handleReset}
            onReload={this.handleReload}
            onClose={this.handleModalClose}
          />
        );
      case "inline":
        return (
          <InlineFallback
            chunk={chunk}
            summary={summary}
            onRetry={this.handleReset}
            onReload={this.handleReload}
            className={this.props.className}
          />
        );
      case "panel":
        return (
          <ErrorFallbackPanel
            chunk={chunk}
            summary={summary}
            onRetry={this.handleReset}
            onReload={this.handleReload}
            onClose={this.props.onClose}
            className={this.props.className}
          />
        );
    }
  }
}
