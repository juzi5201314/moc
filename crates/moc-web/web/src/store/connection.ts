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
  type PricingCandidate,
  type PricingCatalogStatus,
} from "@/protocol/types";
import { useSessionMeta } from "./session-meta";

export type ConnectionState = {
  status: ConnectionStatus;
  server: InitializeResult | null;
  config: ConfigGetResult | null;
  /** 内置斜杠命令元数据，来自后端命令注册表（`/commands.json`）。 */
  commands: CommandMeta[];
  /** 在线模型价格目录状态；按需加载或通过 `pricing/updated` 实时推送。 */
  pricingStatus: PricingCatalogStatus | null;
  /** 正在手动或后台刷新在线价格目录。 */
  pricingRefreshing: boolean;
  /** 每次价格目录更新递增，用于触发已打开的用量视图重新拉取含单价的统计。 */
  pricingRevision: number;
  /** 技能目录变更计数，用于刷新已打开的列表。 */
  skillsRevision: number;
  handshakeError: RpcError | null;
  /** 曾经成功握手过：用于区分「首次连不上」与「断线重连」。 */
  everOnline: boolean;
  refreshConfig: (options?: { fresh?: boolean }) => Promise<void>;
  refreshCommands: () => Promise<void>;
  refreshPricingStatus: () => Promise<PricingCatalogStatus | null>;
  refreshPricing: (source?: string) => Promise<PricingCatalogStatus>;
  suggestPricing: (modelId: string, query?: string) => Promise<PricingCandidate[]>;
  setPricingAlias: (modelId: string, target: string | null) => Promise<PricingCatalogStatus>;
};

let configInFlight: Promise<void> | null = null;
let configSeq = 0;

export const useConnection = create<ConnectionState>()((set, get) => ({
  status: "offline",
  server: null,
  config: null,
  commands: [],
  pricingStatus: null,
  pricingRefreshing: false,
  pricingRevision: 0,
  skillsRevision: 0,
  handshakeError: null,
  everOnline: false,
  refreshConfig: (options) => {
    if (!options?.fresh && configInFlight) return configInFlight;
    const seq = ++configSeq;
    const task = (async () => {
      const prev = useConnection.getState().config;
      const config = await rpc.call<ConfigGetResult>("config/get", {});
      if (seq !== configSeq) return;
      // 有效语言变了：tips、命令、设置说明等 core 文案按握手与读取时的语言生成，整页重载让两端一并切换。
      if (prev && resolveLocale(prev.language) !== resolveLocale(config.language)) {
        window.location.reload();
        return;
      }
      setLanguage(config.language);
      set({ config });
    })().finally(() => {
      if (configInFlight === task) configInFlight = null;
    });
    configInFlight = task;
    return task;
  },
  refreshCommands: async () => {
    const response = await fetch("/commands.json");
    if (response.ok) set({ commands: await response.json() });
  },
  refreshPricingStatus: async () => {
    const reply = await rpc.call<ConfigReply>("config/manage", {
      action: "pricing_status",
    });
    if (reply.kind === "pricing_status") {
      set({ pricingStatus: reply.data, pricingRefreshing: reply.data.refreshing });
      return reply.data;
    }
    return null;
  },
  refreshPricing: async (source?: string) => {
    set({ pricingRefreshing: true });
    try {
      const reply = await rpc.call<ConfigReply>("config/manage", {
        action: "refresh_pricing",
        ...(source ? { source } : {}),
      });
      if (reply.kind !== "pricing_status") {
        throw new Error(t("sd.bad_reply"));
      }
      set((state) => ({
        pricingStatus: reply.data,
        pricingRefreshing: reply.data.refreshing,
        pricingRevision: state.pricingRevision + 1,
      }));
      await get().refreshConfig({ fresh: true });
      return reply.data;
    } finally {
      set({ pricingRefreshing: false });
    }
  },
  suggestPricing: async (modelId: string, query?: string) => {
    const reply = await rpc.call<ConfigReply>("config/manage", {
      action: "pricing_suggest",
      model_id: modelId,
      ...(query?.trim() ? { query: query.trim() } : {}),
    });
    if (reply.kind !== "pricing_suggestions") {
      throw new Error(t("sd.bad_reply"));
    }
    return reply.data;
  },
  setPricingAlias: async (modelId: string, target: string | null) => {
    const reply = await rpc.call<ConfigReply>("config/manage", {
      action: "set_pricing_alias",
      model_id: modelId,
      ...(target ? { target } : {}),
    });
    if (reply.kind !== "pricing_status") {
      throw new Error(t("sd.bad_reply"));
    }
    set((state) => ({
      pricingStatus: reply.data,
      pricingRefreshing: reply.data.refreshing,
      pricingRevision: state.pricingRevision + 1,
    }));
    await get().refreshConfig({ fresh: true });
    return reply.data;
  },
}));

export function dismissStartupTip(): void {
  const { server } = useConnection.getState();
  if (server?.startup_tip) {
    useConnection.setState({ server: { ...server, startup_tip: null } });
  }
}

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
  await useConnection.getState().refreshConfig({ fresh: true });
}

rpc.on("pricing/updated", (status) => {
  useConnection.setState((state) => ({
    pricingStatus: status,
    pricingRefreshing: status.refreshing,
    pricingRevision: state.pricingRevision + 1,
  }));
  void useConnection
    .getState()
    .refreshConfig({ fresh: true })
    .catch(() => undefined);
});

rpc.on("skills/changed", () => {
  useConnection.setState((state) => ({ skillsRevision: state.skillsRevision + 1 }));
});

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
