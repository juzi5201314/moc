// 懒加载分包错误边界：弱网或静态资源拉取失败时给出可恢复的重试/关闭入口，避免整页白屏。

import { AlertCircleIcon, RefreshCwIcon } from "lucide-react";
import { Component, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";

function ChunkErrorFallback({
  variant,
  onRetry,
  onDismiss,
}: {
  variant: "page" | "panel" | "modal";
  onRetry: () => void;
  onDismiss?: () => void;
}) {
  const t = useT();
  const body = (
    <div
      role="alert"
      className="flex max-w-sm flex-col items-center gap-3 rounded-2xl bg-popover px-5 py-6 text-center shadow-[var(--elevation-dialog)]"
    >
      <AlertCircleIcon className="size-5 text-destructive" />
      <p className="text-ui text-foreground">{t("common.chunk_failed")}</p>
      <div className="flex items-center gap-2">
        {onDismiss && (
          <Button type="button" size="sm" variant="ghost" onClick={onDismiss}>
            {t("common.close")}
          </Button>
        )}
        <Button type="button" size="sm" variant="secondary" onClick={onRetry}>
          <RefreshCwIcon className="size-3.5" />
          {t("common.retry")}
        </Button>
      </div>
    </div>
  );

  if (variant === "modal") {
    return (
      <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4">
        {body}
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-40 w-full flex-1 items-center justify-center p-4">{body}</div>
  );
}

type Props = {
  variant?: "page" | "panel" | "modal";
  resetKey?: string | number | boolean;
  onDismiss?: () => void;
  children: ReactNode;
};

type State = {
  failed: boolean;
};

export class ChunkErrorBoundary extends Component<Props, State> {
  state: State = { failed: false };

  static getDerivedStateFromError(): State {
    return { failed: true };
  }

  componentDidUpdate(prevProps: Props) {
    if (this.state.failed && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ failed: false });
    }
  }

  private handleRetry = () => {
    window.location.reload();
  };

  private handleDismiss = () => {
    this.setState({ failed: false });
    this.props.onDismiss?.();
  };

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <ChunkErrorFallback
        variant={this.props.variant ?? "page"}
        onRetry={this.handleRetry}
        onDismiss={this.props.onDismiss ? this.handleDismiss : undefined}
      />
    );
  }
}
