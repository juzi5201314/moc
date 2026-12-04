// 单终端实例标签视图：整页懒加载 xterm，按工作区 cwd 查找指定 ptyId 附着。
// 若对应 PTY 已销毁（例如页面刷新前服务重启），提供原地一键新建替换。

import { PlusIcon } from "lucide-react";
import { lazy, Suspense, useEffect, useState } from "react";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { openNewTerminalTab } from "@/store/panel-actions";
import { useSessions } from "@/store/sessions";
import { refreshTerminals, useTerminals } from "@/store/terminal";
import { useTranscript } from "@/store/transcript";

const XtermView = lazy(() => import("./xterm-view"));

export function TerminalTabView({ sessionId, ptyId }: { sessionId: string; ptyId: number }) {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const draft = useSessions((state) => state.draftSession);
  const cwd = useTranscript((state) =>
    isDraft ? draft?.cwd : state.bySession[sessionId]?.info.cwd,
  );
  const bucket = useTerminals((state) => (cwd ? state.byCwd[cwd] : undefined));
  const item = bucket?.items.find((entry) => entry.id === ptyId);
  const [probed, setProbed] = useState(Boolean(bucket));

  useEffect(() => {
    if (!cwd) return;
    if (useTerminals.getState().byCwd[cwd]?.items.some((entry) => entry.id === ptyId)) {
      setProbed(true);
      return;
    }
    let alive = true;
    setProbed(false);
    void refreshTerminals(cwd, false).finally(() => {
      if (alive) setProbed(true);
    });
    return () => {
      alive = false;
    };
  }, [cwd, ptyId]);

  if (!cwd) return <PanelEmpty title={t("term.no_cwd")} />;
  if (!item) {
    if (!probed) {
      return <p className="px-4 py-6 text-xs text-text-tertiary">{t("insp.term_load")}</p>;
    }
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 py-12 text-center">
        <p className="text-ui text-muted-foreground">{t("term.ended")}</p>
        <Button
          size="xs"
          variant="secondary"
          className="h-7 px-2.5"
          onClick={() =>
            void openNewTerminalTab(sessionId, cwd, { replaceKey: `terminal:${ptyId}` })
          }
        >
          <PlusIcon data-icon="inline-start" />
          {t("term.new")}
        </Button>
      </div>
    );
  }

  return (
    <div className="h-full min-h-0 flex-1">
      <Suspense
        fallback={<p className="px-4 py-6 text-xs text-text-tertiary">{t("term.loading")}</p>}
      >
        <XtermView terminal={item} />
      </Suspense>
    </div>
  );
}
