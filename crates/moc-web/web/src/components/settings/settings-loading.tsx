import { Loader2Icon } from "lucide-react";
import { type ComponentType, type ReactNode, useEffect, useRef } from "react";
import { createStore, useStore } from "zustand";
import { useDelayedFlag } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import { useMobile, useTouchInput } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { useUi } from "@/store/ui";

/** 短请求只预留位置，慢请求在当前区域淡入提示。 */
export function SettingsLoading({ label, className }: { label?: string; className?: string }) {
  const t = useT();
  const visible = useDelayedFlag(true);
  return (
    <div aria-busy="true" className={cn("flex items-center justify-center py-16", className)}>
      {visible && (
        <div
          role="status"
          className="moc-fade-in flex items-center gap-2 text-ui text-text-tertiary"
        >
          <Loader2Icon aria-hidden="true" className="size-3.5 shrink-0 animate-spin" />
          {label ?? t("common.loading")}
        </div>
      )}
    </div>
  );
}

/** 分包到达即可展示，避免 Suspense 的回退节流把很短的本机加载延长到数百毫秒。 */
export function settingsModule<P extends object>(load: () => Promise<ComponentType<P>>) {
  const store = createStore<{ Content?: ComponentType<P>; loading: boolean; error?: string }>(
    () => ({ loading: false }),
  );
  async function preload() {
    const { loading, Content } = store.getState();
    if (loading || Content) return;
    store.setState({ loading: true, error: undefined });
    try {
      store.setState({ Content: await load(), loading: false });
    } catch (error) {
      store.setState({ loading: false, error: String(error) });
    }
  }
  return { store, preload };
}

export function SettingsContent<P extends object>({
  source,
  children,
  dialog,
}: {
  source: ReturnType<typeof settingsModule<P>>;
  dialog?: boolean;
  children: (Content: ComponentType<P>) => ReactNode;
}) {
  const t = useT();
  const { Content, error } = useStore(source.store);
  useEffect(() => {
    void source.preload();
  }, [source]);
  if (Content) return children(Content);
  const status = error ? (
    <div className="flex flex-col items-center gap-2 py-16 text-ui text-destructive">
      {t("sd.load_failed", { error })}
      <Button size="sm" variant="secondary" onClick={source.preload}>
        {t("common.retry")}
      </Button>
    </div>
  ) : (
    <SettingsLoading />
  );
  if (!dialog) return status;
  return (
    <div className="flex flex-1 items-center justify-center">
      <DialogTitle className="sr-only">{t("sb.settings")}</DialogTitle>
      <DialogDescription className="sr-only">{t("common.loading")}</DialogDescription>
      {status}
    </div>
  );
}

export function SettingsFrame({ children }: { children: ReactNode }) {
  const open = useUi((state) => state.settings.open);
  const mobile = useMobile();
  const touch = useTouchInput();
  const returnFocus = useRef<HTMLElement | null>(null);
  return (
    <Dialog open={open} onOpenChange={(open) => useUi.getState().set({ settings: { open } })}>
      <DialogContent
        className="flex h-(--moc-viewport-height) w-screen max-w-none flex-col gap-0 overflow-hidden rounded-none p-0 pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)] sm:max-w-none md:h-[min(760px,90dvh)] md:w-[min(1040px,94vw)] md:flex-row md:rounded-2xl md:pt-0 md:pb-0 [&>[data-slot=dialog-close]]:max-md:top-[calc(0.75rem+env(safe-area-inset-top))] [&>[data-slot=dialog-close]]:max-md:right-3"
        onOpenAutoFocus={(event) => {
          returnFocus.current =
            document.activeElement instanceof HTMLElement ? document.activeElement : null;
          // 移动端或触屏设备打开设置时不自动聚焦搜索框，避免一进设置就被虚拟键盘遮挡半屏。
          if (mobile || touch) {
            event.preventDefault();
            (event.currentTarget as HTMLElement).focus();
          }
        }}
        onCloseAutoFocus={(event) => {
          const target = returnFocus.current;
          returnFocus.current = null;
          if (!target?.isConnected) return;
          event.preventDefault();
          target.focus();
        }}
        onPointerDownOutside={(event) => {
          if (event.target instanceof Element && event.target.closest("[data-sonner-toaster]")) {
            event.preventDefault();
          }
        }}
        onInteractOutside={(event) => {
          if (event.target instanceof Element && event.target.closest("[data-sonner-toaster]")) {
            event.preventDefault();
          }
        }}
      >
        {children}
      </DialogContent>
    </Dialog>
  );
}
