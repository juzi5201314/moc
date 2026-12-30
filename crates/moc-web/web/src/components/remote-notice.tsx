import { useEffect } from "react";
import { toast } from "sonner";
import { useT } from "@/lib/i18n";
import { isDirect } from "@/lib/remote-entry";
import { formatCode } from "@/protocol/approval";
import { decideApproval, useRemote } from "@/store/remote";

/** 面板关闭时只提示队首申请，不弹出会抢走键盘焦点的模态框。 */
export function RemoteNotice() {
  const t = useT();
  useEffect(() => {
    if (!isDirect || location.protocol !== "http:") return;
    const key = "moc-direct-http-notice";
    try {
      if (localStorage.getItem(key)) return;
      localStorage.setItem(key, "1");
    } catch {
      // 浏览器禁用存储时，提示仍不阻塞登录。
    }
    toast.info(t("direct.http"), { id: key });
  }, [t]);
  const status = useRemote((state) => (state.connected && !state.open ? state.status : null));
  const direct = status?.direct.pending[0];
  const { id, code, name, origin } = direct ?? status?.pending[0] ?? {};
  const mode = direct ? "Direct" : status?.standard ? "Standard" : "Quick";
  useEffect(() => {
    if (!id || !code) return;
    const decide = async (allow: boolean) => {
      const isDirectRequest = mode === "Direct";
      await decideApproval(isDirectRequest, id, allow);
      const state = useRemote.getState();
      if (
        isDirectRequest
          ? state.directFailure || state.directPending
          : state.failure || state.pending
      ) {
        state.setOpen(true);
      }
    };
    const key = toast(`${mode} · ${formatCode(code)}`, {
      id,
      description: `${name} · ${origin} — ${t("approval.verify")}`,
      duration: Number.POSITIVE_INFINITY,
      action: { label: t("approval.allow"), onClick: () => void decide(true) },
      cancel: { label: t("approval.deny"), onClick: () => void decide(false) },
    });
    return () => {
      toast.dismiss(key);
    };
  }, [id, code, name, origin, mode, t]);
  return null;
}
