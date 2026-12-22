// 关闭未保存文件标签的确认框（挂载在检查面板顶层，跨分组共享）。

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
import { closeTab, saveFile, useFiles } from "@/store/files";

export function FileCloseConfirm({ sessionId }: { sessionId: string }) {
  const t = useT();
  const closing = useFiles((state) => state.bySession[sessionId]?.closing);
  const dismiss = () =>
    useFiles.setState((state) => {
      const current = state.bySession[sessionId];
      return current
        ? { bySession: { ...state.bySession, [sessionId]: { ...current, closing: undefined } } }
        : state;
    });
  return (
    <AlertDialog open={closing !== undefined} onOpenChange={(open) => !open && dismiss()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("fe.close_q", { title: closing?.title ?? "" })}</AlertDialogTitle>
          <AlertDialogDescription>{t("fe.unsaved")}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction
            onClick={() => {
              const key = closing?.key;
              dismiss();
              if (key) closeTab(sessionId, key, true);
            }}
          >
            {t("fe.discard")}
          </AlertDialogAction>
          <AlertDialogAction
            onClick={() => {
              const key = closing?.key;
              dismiss();
              // 保存失败（如磁盘冲突）时留下标签，由 banner 处理。
              if (key) {
                void saveFile(sessionId, key).then((ok) => {
                  if (ok) closeTab(sessionId, key, true);
                });
              }
            }}
          >
            {t("common.save")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
