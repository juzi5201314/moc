// 单个文件与整个会话共用关闭确认；检查面板收起时也要保护文件草稿。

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
import { useT } from "@/lib/i18n";
import {
  closeTab,
  dismissFileClose,
  hasFileEdits,
  isFileDirty,
  saveFile,
  useFiles,
} from "@/store/files";
import { closeSession } from "@/store/lifecycle";

export function FileCloseConfirm({ sessionId }: { sessionId: string }) {
  const t = useT();
  const closing = useFiles((state) => state.bySession[sessionId]?.closing);
  const sessionTabs = useFiles((state) => {
    const files = state.bySession[sessionId];
    return files?.closingSession ? files.tabs : undefined;
  });
  const dismiss = () => dismissFileClose(sessionId);
  const decide = (action: "save" | "discard") => {
    if (sessionTabs) {
      void closeSession(sessionId, action);
    } else if (closing) {
      const { key } = closing;
      if (action === "discard") closeTab(sessionId, key, true);
      else {
        void saveFile(sessionId, key).then((ok) => {
          if (ok && !isFileDirty(sessionId, key)) closeTab(sessionId, key);
        });
      }
    }
  };
  return (
    <AlertDialog open={Boolean(closing || sessionTabs)} onOpenChange={(open) => !open && dismiss()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {sessionTabs ? t("fe.close_session") : t("fe.close_q", { title: closing?.title ?? "" })}
          </AlertDialogTitle>
          <AlertDialogDescription className="max-h-[40dvh] overflow-auto whitespace-pre-wrap break-all">
            {sessionTabs
              ? sessionTabs
                  .filter(hasFileEdits)
                  .map((tab) => tab.target.path)
                  .join("\n")
              : t("fe.unsaved")}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => decide("discard")}>
            {t(sessionTabs ? "fe.discard_all" : "fe.discard")}
          </AlertDialogAction>
          <AlertDialogAction onClick={() => decide("save")}>
            {t(sessionTabs ? "fe.save_all" : "common.save")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
