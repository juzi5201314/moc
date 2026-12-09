// 连接状态、握手结果与 `config/get` 缓存。

import { toast } from "sonner";
import { create } from "zustand";
import { resolveLocale, setLanguage, t } from "@/lib/i18n";
import { clientListeners, rpc } from "@/protocol/client";
import { ErrorCode, type RpcError } from "@/protocol/errors";
import type { ConnectionStatus } from "@/protocol/rpc";
import {
  type CommandMeta,
  type ConfigGetResult,
  type ConfigReply,
  type InitializeResult,
  PROTOCOL_VERSION,
} from "@/protocol/types";
import { useSessionMeta } from "./session-meta";

export type ConnectionState = {
  status: ConnectionStatus;
  server: InitializeResult | null;
  config: ConfigGetResult | null;
  /** 内置斜杠命令元数据，来自后端命令注册表（`/commands.json`）。 */
  commands: CommandMeta[];
  handshakeError: RpcError | null;
  /** 曾经成功握手过：用于区分「首次连不上」与「断线重连」。 */
  everOnline: boolean;
  refreshConfig: () => Promise<void>;
  refreshCommands: () => Promise<void>;
};

export const useConnection = create<ConnectionState>()((set) => ({
  status: "offline",
  server: null,
  config: null,
  commands: [],
  handshakeError: null,
  everOnline: false,
  refreshConfig: async () => {
    const prev = useConnection.getState().config;
    const config = await rpc.call<ConfigGetResult>("config/get", {});
    // 有效语言变了：tips、命令、设置说明等 core 文案按握手与读取时的语言生成，整页重载让两端一并切换。
    if (prev && resolveLocale(prev.language) !== resolveLocale(config.language)) {
      window.location.reload();
      return;
    }
    setLanguage(config.language);
    set({ config });
  },
  refreshCommands: async () => {
    const response = await fetch("/commands.json");
    if (response.ok) set({ commands: await response.json() });
  },
}));

// 内置工作区尚无会话时也记录位置，避免后续发现其他工作区时改变顺序。
useConnection.subscribe(({ config }, previous) => {
  const cwd = config?.default_workspace;
  if (cwd && cwd !== previous.config?.default_workspace) {
    useSessionMeta.getState().trackEmptyWorkspaces([cwd]);
  }
});

const NO_MODELS: ConfigGetResult["models"] = [];
const NO_COMMANDS: CommandMeta[] = [];
const NO_RECENT: string[] = [];
const NO_PINNED: string[] = [];
const NO_LEVELS: Record<string, string> = {};

/** 模型目录选择器：config 未加载时返回同一个空数组，避免 `?? []` 每次产生新引用导致无限重渲染。 */
export const selectModels = (state: ConnectionState) => state.config?.models ?? NO_MODELS;
/** WebUI 使用排除固定项后补足名额的列表；旧服务端仍使用原 Recent。 */
export const selectRecentModels = (state: ConnectionState) =>
  state.config?.unpinned_recent_models ?? state.config?.recent_models ?? NO_RECENT;
/** 固定的裸模型 ID，按固定顺序排列。 */
export const selectPinnedModels = (state: ConnectionState) =>
  state.config?.pinned_models ?? NO_PINNED;
/** 按模型 ID 记忆的思考等级；同 `selectModels` 的稳定空对象理由。 */
export const selectModelLevels = (state: ConnectionState) =>
  state.config?.model_levels ?? NO_LEVELS;
/** 内置命令元数据选择器；同 `selectModels` 的稳定空数组理由。 */
export const selectCommands = (state: ConnectionState) => state.commands ?? NO_COMMANDS;
/** 特性开关快照选择器：config 未加载时为 undefined，消费方按「全部开启」处理。 */
export const selectFeatures = (state: ConnectionState) => state.config?.features;

/** 保存固定偏好后刷新权威快照，不修改会话模型或最近使用时间。 */
export async function setModelPinned(modelId: string, pinned: boolean): Promise<void> {
  await rpc.call<ConfigReply>("config/manage", {
    action: "pin_model",
    model_id: modelId,
    pinned,
  });
  await useConnection.getState().refreshConfig();
}

clientListeners.status.add((status) => useConnection.setState({ status }));
clientListeners.ready.add((server) => {
  useConnection.setState({ server, handshakeError: null, everOnline: true });
  void useConnection.getState().refreshConfig();
  void useConnection.getState().refreshCommands();
});
clientListeners.handshakeError.add((handshakeError) => {
  useConnection.setState({ handshakeError });
  // 版本不兼容不再自动重连，是用户必须干预的终态，不能只靠状态点传达。
  if (handshakeError.code === ErrorCode.UnsupportedProtocolVersion) {
    const serverVersion = (handshakeError.data as { server_version?: string } | undefined)
      ?.server_version;
    toast.error(
      t("conn.version_mismatch", {
        server: serverVersion ?? t("sb.unknown"),
        client: PROTOCOL_VERSION,
      }),
    );
  }
});
