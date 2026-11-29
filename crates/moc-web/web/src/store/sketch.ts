// 全局画板浮层调度：Agent 主对话与 Image Playground 共用同一套懒加载画板弹窗。

import { create } from "zustand";
import type { SketchDocument, SketchResult } from "@/components/sketch/types";

export type SketchOpenRequest = {
  /** 已有矢量文档：用于发送前无损二次编辑。 */
  initialDocument?: SketchDocument;
  /** 以已有图片打底标注。 */
  backgroundImage?: { src: string; name?: string };
  /** 是否在确认按钮旁提供「Replace / Append」临时切换（编辑已有草稿附件时开启）。 */
  allowReplace?: boolean;
  /** 默认建议导出文件名。 */
  defaultName?: string;
  onConfirm: (result: SketchResult) => void | Promise<void>;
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
