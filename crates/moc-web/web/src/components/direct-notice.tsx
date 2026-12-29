import { useEffect } from "react";
import { toast } from "sonner";
import { useT } from "@/lib/i18n";
import { isDirect } from "@/lib/remote-entry";
import { useRemote } from "@/store/remote";

/** 面板关闭时只提示队首申请，不弹出会抢走键盘焦点的模态框。 */
export function DirectNotice() {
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
  const first = useRemote((state) =>
    state.connected && !state.open ? state.status?.direct.pending[0] : undefined,
  );
  const { id, code, name, origin } = first ?? {};
  useEffect(() => {
    if (!id || !code) return;
    const decide = async (allow: boolean) => {
      await useRemote.getState().directAct({ action: "direct_decide", id, allow });
      if (useRemote.getState().directFailure) useRemote.getState().setOpen(true);
    };
    const key = toast(`Direct · ${code.slice(0, 3)} ${code.slice(3)}`, {
      id,
      description: `${name} · ${origin} — ${t("direct.verify")}`,
      duration: Number.POSITIVE_INFINITY,
      action: { label: t("direct.allow"), onClick: () => void decide(true) },
      cancel: { label: t("direct.deny"), onClick: () => void decide(false) },
    });
    return () => {
      toast.dismiss(key);
    };
  }, [id, code, name, origin, t]);
  return null;
}
