// 会话级交互组件产物（`artifact://widgets/<name>.html`）的轻量缓存与热刷新 store。
// 通过现有 `resource/read` RPC 拉取，并在 `write` / `edit` 完成或本轮结束时自动静默检查更新。

import { isWidgetArtifactUri } from "@/components/ai-elements/widget-fence";
import { type ArtifactEntry, artifactKey, createArtifactStore } from "./artifact-store";

export type WidgetArtifactEntry = ArtifactEntry;

export const widgetArtifactKey = artifactKey;

const widgetArtifacts = createArtifactStore({
  isArtifactUri: isWidgetArtifactUri,
  nonUtf8Error: "Widget artifact is not a readable UTF-8 HTML file.",
});

export const useWidgetArtifacts = widgetArtifacts.useStore;

/** 释放指定会话缓存的交互组件产物与序列号记录。 */
export const dropSessionWidgetArtifacts = widgetArtifacts.dropSession;

/** 读取或刷新指定会话的 `artifact://widgets/<name>.html`；内容未变时不触发无意义重渲染。 */
export const loadWidgetArtifact = widgetArtifacts.load;

/** 静默重查指定会话已缓存的所有 widget 产物（或仅重查命中的 URI）。 */
export const refreshWidgetArtifacts = widgetArtifacts.refresh;
