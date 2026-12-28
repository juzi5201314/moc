import { useEffect } from "react";
import { create } from "zustand";
import { t } from "@/lib/i18n";
import { clientListeners, rpc } from "@/protocol/client";
import type { SessionPermission, SessionPermissionOptionsResult } from "@/protocol/types";
import type { DraftSession } from "./sessions";

type Options = SessionPermissionOptionsResult;
type Entry = { options?: Options; error?: string; pending?: Promise<Options> };
const draft = "draft-session";

// 会话与目录分别缓存；旧连接或旧目录的异步结果不能发布到当前菜单。
export const usePermissions = create<{ byKey: Record<string, Entry>; epoch: number }>(() => ({
  byKey: {},
  epoch: 0,
}));

export function permissionKey(id: string, cwd?: string) {
  return id === draft ? `cwd:${cwd ?? ""}` : `id:${id}`;
}

export function invalidatePermissions() {
  usePermissions.setState((state) => ({ byKey: {}, epoch: state.epoch + 1 }));
}

clientListeners.status.add((status) => {
  if (status === "offline") invalidatePermissions();
});
clientListeners.ready.add(invalidatePermissions);

export function permissionOptions(id: string, cwd?: string, refresh = false): Promise<Options> {
  const key = permissionKey(id, cwd);
  const current = usePermissions.getState().byKey[key];
  if (current?.pending) return current.pending;
  if (!refresh && current?.options) return Promise.resolve(current.options);
  const params = id === draft ? { cwd } : { session_id: id };
  const publish = (entry: Entry) =>
    usePermissions.setState((state) => ({ byKey: { ...state.byKey, [key]: entry } }));
  const pending = rpc
    .call<Options>("session/permission_options", params)
    .then((options) => {
      if (
        usePermissions.getState().byKey[key]?.pending !== pending ||
        !options?.version ||
        !options.modes?.length
      ) {
        throw new Error(t("perm.refresh"));
      }
      publish({ options });
      return options;
    })
    .catch((error: unknown) => {
      if (usePermissions.getState().byKey[key]?.pending === pending)
        publish({ error: String(error) });
      throw error;
    });
  publish({ pending, options: current?.options });
  return pending;
}

export function usePermissionOptions(id: string, cwd?: string) {
  const key = permissionKey(id, cwd);
  const entry = usePermissions((state) => state.byKey[key]);
  const epoch = usePermissions((state) => state.epoch);
  useEffect(() => {
    if (id === draft && !cwd) return;
    if (epoch === usePermissions.getState().epoch)
      void permissionOptions(id, cwd).catch(() => undefined);
  }, [id, cwd, epoch]);
  return entry;
}

export function draftPermission(value: DraftSession, options: Options): SessionPermission {
  // 没有用户明确改选时，旧的宿主权限偏好不能替项目取消沙盒。
  if (value.permissionTouched) return value.permission;
  const project = options.modes.find((item) => item.mode === options.default_mode);
  if (value.useProjectPermission || !project?.available) return options.default_mode;
  if (
    (value.permission === "full" || value.permission === "yolo") &&
    options.default_mode !== "full"
  )
    return options.default_mode;
  return value.permission;
}

export function requireAvailable(options: Options, mode: SessionPermission) {
  const item = options.modes.find((item) => item.mode === mode);
  if (!item?.available) throw new Error(item?.reason ?? t("perm.refresh"));
}
