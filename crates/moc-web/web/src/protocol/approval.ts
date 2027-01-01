// 只有本次浏览器的 HttpOnly Cookie 能领取授权。确认码仅供两端核对。
export type ApprovalState = "waiting" | "denied" | "expired" | "failed" | "busy" | "granted";

export function formatCode(code: string) {
  return `${code.slice(0, 3)} ${code.slice(3)}`;
}

export function requestApproval(update: (state: ApprovalState, code?: string) => void) {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout>;
  let code: string | undefined;
  let finished = false;
  let busy = false;

  async function poll() {
    if (finished || busy || document.hidden) return;
    busy = true;
    try {
      const response = await fetch(code ? "/auth/claim" : "/auth/request", {
        method: "POST",
        redirect: "error",
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]),
      });
      if (controller.signal.aborted) return;
      if (response.status !== 202) {
        const value = response.ok ? await response.json() : null;
        if (controller.signal.aborted) return;
        if (value === true) {
          finished = true;
          update("granted");
          return;
        }
        if (typeof value !== "string" || !/^\d{6}$/.test(value)) {
          finished = true;
          const errors: Record<number, ApprovalState> = {
            403: "denied",
            410: "expired",
            429: "busy",
          };
          update(errors[response.status] ?? "failed");
          return;
        }
        code = value;
        update("waiting", code);
      }
      timer = setTimeout(poll, 1500);
    } catch {
      finished = true;
      if (!controller.signal.aborted) update("failed");
    } finally {
      busy = false;
    }
  }

  const resume = () => {
    clearTimeout(timer);
    if (!document.hidden) timer = setTimeout(poll, 0);
  };
  document.addEventListener("visibilitychange", resume);
  resume();
  return () => {
    controller.abort();
    clearTimeout(timer);
    document.removeEventListener("visibilitychange", resume);
  };
}
