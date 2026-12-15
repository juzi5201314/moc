// 探测结果属于当前宿主机，与设置目录、作用域和写入版本无关。
import { create } from "zustand";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type {
  BrowserProbeResult,
  ChoiceOption,
  ConfigAction,
  ConfigReply,
  ExecutableKind,
} from "@/protocol/types";

function discovery<T>(query: (refresh: boolean) => Promise<T>) {
  return create<{
    data?: T;
    loading: boolean;
    error?: string;
    load: (refresh?: boolean) => Promise<void>;
  }>()((set, get) => ({
    loading: false,
    async load(refresh = false) {
      if (get().loading) return;
      set({ loading: true, error: undefined });
      try {
        const data = await query(refresh);
        set({ data, loading: false });
      } catch (err) {
        set({ loading: false, error: err instanceof Error ? err.message : String(err) });
      }
    },
  }));
}

function choices(kind: ExecutableKind) {
  return discovery<ChoiceOption[]>(async (refresh) => {
    const action: ConfigAction = { action: "executable_choices", kind, refresh };
    const reply = await rpc.call<ConfigReply>("config/manage", action);
    if (reply.kind !== "executable_choices") throw new Error(t("sd.bad_reply"));
    return reply.data;
  });
}

export const useShellChoices = choices("shell");
export const useBrowserChoices = choices("browser");
export const useBrowserProbe = discovery((refresh) =>
  rpc.call<BrowserProbeResult>("browser/probe", { refresh }),
);
