// 主对话流底部极克制浏览器等待提示条：即使右侧 Inspector 折叠，用户也不会错过 AI 的浏览器人工介入请求。
import { GlobeIcon } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { controlBrowser, useBrowser } from "@/store/browser";
import { usePanel } from "@/store/panel";

export function BrowserWaitingBar({ sessionId }: { sessionId: string }) {
  const t = useT();
  const state = useBrowser((store) => store.bySession[sessionId]?.state);
  if (!state?.active) return null;
  const waiting = state.control_mode === "waiting_for_user" || Boolean(state.agent_waiting_control);
  if (!waiting) return null;

  const reason =
    state.control_mode === "waiting_for_user"
      ? state.pause_reason || t("br.pause_banner_title")
      : t("br.ai_waiting_desc");

  const openBrowser = () => {
    usePanel.getState().openTab(sessionId, { kind: "browser" });
  };

  const resume = async () => {
    try {
      await controlBrowser(sessionId, "release");
    } catch (error) {
      toast.error(String(error));
    }
  };

  return (
    <div className="mx-auto mb-2 flex w-full max-w-[var(--moc-chat-max-width)] items-center justify-between gap-3 px-4">
      <div className="flex w-full items-center justify-between gap-3 rounded-xl bg-secondary/90 px-3 py-2 text-xs">
        <div className="flex min-w-0 items-center gap-2">
          <GlobeIcon className="size-3.5 shrink-0 text-warn" />
          <span className="truncate text-foreground">{reason}</span>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <Button size="xs" variant="ghost" onClick={openBrowser}>
            {t("br.open_panel")}
          </Button>
          <Button size="xs" variant="success" onClick={() => void resume()}>
            {t("br.resume_ai")}
          </Button>
        </div>
      </div>
    </div>
  );
}
