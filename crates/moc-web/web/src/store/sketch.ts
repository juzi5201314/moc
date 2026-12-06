// 全局画板浮层调度：Agent 主对话、对话内联画板二次编辑与 Image Playground 共用同一套懒加载画板弹窗。

import { create } from "zustand";
import type { CanvasMode, SketchDocument, SketchResult } from "@/components/sketch/types";

export type SketchOpenRequest = {
  /** 已有矢量文档：用于发送前无损二次编辑或从对话画板一键接管编辑。 */
  initialDocument?: SketchDocument;
  /** 以已有图片打底标注。 */
  backgroundImage?: { src: string; name?: string };
  /** 来源会话画板 URI（如 `artifact://sketches/auth-v1.json`）；编辑后保存为递增新版本。 */
  sourceUri?: string;
  /** 建议标题（写入新版本 JSON 顶层 `"title"`）。 */
  title?: string;
  /** 所属会话 ID（用于自动保存不可变新版本快照）。 */
  sessionId?: string;
  /** 无初始文档与底图时的默认画布模式（对话入口默认无限画布，Image Playground 默认固定画幅）。 */
  defaultCanvasMode?: CanvasMode;
  /** 本地自动草稿恢复隔离作用域（按入口隔离，避免草稿串台）。 */
  draftScope?: "chat" | "playground";
  /** 是否在确认按钮旁提供「Replace / Append」临时切换（编辑已有草稿附件时开启）。 */
  allowReplace?: boolean;
  /** 默认建议导出文件名。 */
  defaultName?: string;
  /** 确认回传输入框（主操作）。 */
  onConfirm: (result: SketchResult) => void | Promise<void>;
  /** 可选“仅保存新版本快照（不附入输入框）”回调。 */
  onSaveVersion?: (result: SketchResult) => void | Promise<void>;
};

type SketchModalState = {
  request: SketchOpenRequest | null;
  open: (request: SketchOpenRequest) => void;
  close: () => void;
};

export const useSketchModal = create<SketchModalState>()((set) => ({
  request: null,
  open: (request) => set({ request }),
  close: () => set({ request: null }),
}));

export function openSketch(request: SketchOpenRequest): void {
  useSketchModal.getState().open(request);
}
