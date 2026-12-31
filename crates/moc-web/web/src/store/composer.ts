// 每个会话一份输入草稿与待发区（插队 steer / 排队 queue）。

import { nanoid } from "nanoid";
import { create } from "zustand";
import type { SketchDocument } from "@/components/sketch/types";
import type { ImageComment } from "@/lib/image-attachments";
import { createPaste, pasteToken, type TextPaste } from "@/lib/pastes";
import { remapFileRefs, remapImageRefs, uniqueRefName } from "@/lib/refs";
import type {
  GrillIntensity,
  ImageDetail,
  ImageSource,
  InputPart,
  PromptMode,
} from "@/protocol/types";

export type Attachment = {
  id: string;
  name: string;
  source: ImageSource;
  /** 草稿中的会话编号，取回队列项或恢复草稿时随正文同步调整。 */
  number?: number;
  detail?: ImageDetail;
  /** 选区裁图和批注一起排队、编辑或删除，发送时再按最终图片顺序编号。 */
  comment?: ImageComment;
  /** 草图矢量源数据：仅在前端内存保留，用于发送前无损二次编辑，不发给后端。 */
  sketch?: SketchDocument;
  /** 若该草图已保存为不可变会话画板，记录其 URI（如 `artifact://sketches/sketch-v1.json`）便于后续版本递增。 */
  sketchUri?: string;
};

/** 正文用 `#name` 指代文件；core 按模型能力决定是否另发送音视频内容。 */
export type ComposerFile = {
  id: string;
  /** 引用名（不含 `#`），本条消息内唯一。 */
  name: string;
  size: number;
  /** core 所在机器上的绝对路径；草稿会话里尚未上传的浏览器文件没有路径。 */
  path?: string;
  /** 待上传的浏览器文件：草稿会话在发送、真正建出会话后再上传。 */
  blob?: File;
  uploading?: boolean;
};

export type PendingItem = {
  /** 队列使用 Core 项 ID，Steer 和待核对副本使用本地 ID。 */
  key: string;
  kind: "steer" | "queue";
  /** steer 被 core 接受后的 ID。 */
  steerId?: number;
  targetOperationId?: string;
  locked?: boolean;
  shell?: boolean;
  local?: "unknown" | "draft";
  recovered?: Draft;
  text: string;
  images: Attachment[];
  files: ComposerFile[];
  /** 仅本条提示生效的执行模式（`/ask` 入队时携带）。 */
  mode?: PromptMode;
};

export type Draft = {
  text: string;
  images: Attachment[];
  files: ComposerFile[];
  pastes?: TextPaste[];
  /** 仅随尚未提交的 `/plan` 胶囊生效，不提前切换会话模式。 */
  planGrill?: GrillIntensity;
  /** 从队列取回的提示按原模式重发，不再解析斜杠或 Shell。 */
  prompt?: { mode?: PromptMode; order: Array<string | number> };
};

export type ComposerState = {
  drafts: Record<string, Draft>;
  pending: Record<string, PendingItem[]>;
  setText: (sessionId: string, text: string) => void;
  addPaste: (sessionId: string, paste: TextPaste) => void;
  updatePaste: (sessionId: string, id: string, content: string) => void;
  removePaste: (sessionId: string, id: string) => void;
  addImage: (sessionId: string, image: Attachment, base?: number) => number;
  /** 原地更新已有图片附件（草图二次编辑/底图标注替换模式，保持 `#N` 序号不变）。 */
  updateImage: (sessionId: string, id: string, patch: Partial<Omit<Attachment, "id">>) => void;
  /** 删除图片并改写正文：它的 `#N` 引用随之删除，后面的序号依次前移。 */
  removeImage: (sessionId: string, id: string) => void;
  addFile: (sessionId: string, file: ComposerFile) => void;
  updateFile: (sessionId: string, id: string, patch: Partial<ComposerFile>) => void;
  /** 删除文件并删掉正文里它的 `#name` 引用。 */
  removeFile: (sessionId: string, id: string) => void;
  clearDraft: (sessionId: string) => void;
  /** 清理一批临时草稿键（如 Ask 提交或跳过后释放按题隔离的草稿）。 */
  deleteDrafts: (keys: readonly string[]) => void;
  restore: (sessionId: string, draft: Draft) => void;
  pushPending: (sessionId: string, item: PendingItem, front?: boolean) => void;
  updatePending: (sessionId: string, key: string, patch: Partial<PendingItem>) => void;
  removePending: (sessionId: string, key: string) => void;
  dropSession: (sessionId: string) => void;
};

const EMPTY: Draft = { text: "", images: [], files: [] };

export function imageBase(images: Attachment[]): number {
  return (images[0]?.number ?? 1) - 1;
}

/** 只移动草稿自己的引用，不改已提交消息的 #N。 */
export function rebaseDraftImages(draft: Draft, base: number): Draft {
  const old = imageBase(draft.images);
  if (!draft.images.length || old === base) return draft;
  return {
    ...draft,
    text: remapImageRefs(draft.text, old + draft.images.length, (n) =>
      n > old ? n - old + base : n,
    ),
    images: draft.images.map((image, index) => ({ ...image, number: base + index + 1 })),
  };
}

/** 本次提交前暂存的原始草稿：若后端在持久化前拒绝发送，立即无损还原回输入框。 */
const submittedDrafts = new Map<string, Draft>();

export function stashSubmittedDraft(sessionId: string, draft: Draft): void {
  submittedDrafts.set(sessionId, draft);
}

export function takeSubmittedDraft(sessionId: string): Draft | undefined {
  const draft = submittedDrafts.get(sessionId);
  if (draft) submittedDrafts.delete(sessionId);
  return draft;
}

export const useComposer = create<ComposerState>()((set) => ({
  drafts: {},
  pending: {},
  setText: (sessionId, text) =>
    set((state) => {
      const draft = { ...(state.drafts[sessionId] ?? EMPTY), text };
      if (draft.planGrill && !/^[ \t]*\/plan(?:\s|$)/.test(text)) delete draft.planGrill;
      return { drafts: { ...state.drafts, [sessionId]: draft } };
    }),
  addPaste: (sessionId, paste) =>
    set((state) => {
      const draft = state.drafts[sessionId] ?? EMPTY;
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: { ...draft, pastes: [...(draft.pastes ?? []), paste] },
        },
      };
    }),
  updatePaste: (sessionId, id, content) =>
    set((state) => {
      const draft = state.drafts[sessionId];
      if (!draft) return {};
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: {
            ...draft,
            pastes: draft.pastes?.map((paste) =>
              paste.id === id ? createPaste(id, content) : paste,
            ),
          },
        },
      };
    }),
  removePaste: (sessionId, id) =>
    set((state) => {
      const draft = state.drafts[sessionId];
      if (!draft) return {};
      // 保留载荷供编辑器撤销恢复；预览只显示正文中仍被引用的文本。
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: { ...draft, text: draft.text.replaceAll(pasteToken(id), "") },
        },
      };
    }),
  addImage: (sessionId, image, base = 0) => {
    let number = 0;
    set((state) => {
      const draft = rebaseDraftImages(state.drafts[sessionId] ?? EMPTY, base);
      number = base + draft.images.length + 1;
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: { ...draft, images: [...draft.images, { ...image, number }] },
        },
      };
    });
    return number;
  },
  updateImage: (sessionId, id, patch) =>
    set((state) => {
      const draft = state.drafts[sessionId];
      if (!draft) return {};
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: {
            ...draft,
            images: draft.images.map((image) => (image.id === id ? { ...image, ...patch } : image)),
          },
        },
      };
    }),
  removeImage: (sessionId, id) =>
    set((state) => {
      const draft = state.drafts[sessionId] ?? EMPTY;
      const index = draft.images.findIndex((image) => image.id === id);
      if (index < 0) return {};
      const base = imageBase(draft.images);
      const removed = base + index + 1;
      const text = remapImageRefs(draft.text, base + draft.images.length, (n) =>
        n === removed ? null : n > removed ? n - 1 : n,
      );
      const images = draft.images
        .filter((image) => image.id !== id)
        .map((image, i) => (i < index ? image : { ...image, number: base + i + 1 }));
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: { ...draft, text, images },
        },
      };
    }),
  addFile: (sessionId, file) =>
    set((state) => {
      const draft = state.drafts[sessionId] ?? EMPTY;
      return {
        drafts: { ...state.drafts, [sessionId]: { ...draft, files: [...draft.files, file] } },
      };
    }),
  updateFile: (sessionId, id, patch) =>
    set((state) => {
      const draft = state.drafts[sessionId];
      if (!draft) return {};
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: {
            ...draft,
            files: draft.files.map((file) => (file.id === id ? { ...file, ...patch } : file)),
          },
        },
      };
    }),
  removeFile: (sessionId, id) =>
    set((state) => {
      const draft = state.drafts[sessionId] ?? EMPTY;
      const target = draft.files.find((file) => file.id === id);
      if (!target) return {};
      const text = remapFileRefs(
        draft.text,
        draft.files.map((file) => file.name),
        (name) => (name === target.name ? null : name),
      );
      return {
        drafts: {
          ...state.drafts,
          [sessionId]: { ...draft, text, files: draft.files.filter((file) => file.id !== id) },
        },
      };
    }),
  clearDraft: (sessionId) => set((state) => ({ drafts: { ...state.drafts, [sessionId]: EMPTY } })),
  deleteDrafts: (keys) =>
    set((state) => {
      if (keys.length === 0) return {};
      let changed = false;
      const drafts = { ...state.drafts };
      for (const key of keys) {
        if (key in drafts) {
          delete drafts[key];
          changed = true;
        }
      }
      return changed ? { drafts } : {};
    }),
  restore: (sessionId, draft) =>
    set((state) => ({ drafts: { ...state.drafts, [sessionId]: draft } })),
  pushPending: (sessionId, item, front = false) =>
    set((state) => {
      const list = state.pending[sessionId] ?? [];
      return {
        pending: { ...state.pending, [sessionId]: front ? [item, ...list] : [...list, item] },
      };
    }),
  updatePending: (sessionId, key, patch) =>
    set((state) => ({
      pending: {
        ...state.pending,
        [sessionId]: (state.pending[sessionId] ?? []).map((item) =>
          item.key === key ? { ...item, ...patch } : item,
        ),
      },
    })),
  removePending: (sessionId, key) =>
    set((state) => ({
      pending: {
        ...state.pending,
        [sessionId]: (state.pending[sessionId] ?? []).filter((item) => item.key !== key),
      },
    })),
  dropSession: (sessionId) =>
    set((state) => {
      submittedDrafts.delete(sessionId);
      const hasDraft = sessionId in state.drafts;
      const hasPending = sessionId in state.pending;
      if (!hasDraft && !hasPending) return {};
      const next: Partial<ComposerState> = {};
      if (hasDraft) {
        const { [sessionId]: _, ...rest } = state.drafts;
        next.drafts = rest;
      }
      if (hasPending) {
        const { [sessionId]: _, ...rest } = state.pending;
        next.pending = rest;
      }
      return next;
    }),
}));

/** Ask 某道题在 composer store 里的隔离草稿键，与普通会话草稿互不干扰。 */
export function askDraftKey(requestId: string, questionId: string): string {
  return `ask:${requestId}:${questionId}`;
}

/** 拆出本次可发送的内容；图片引用只从发送副本移除，原始图片留在草稿。 */
export function splitDraftImages(
  draft: Draft,
  acceptsImages: boolean,
): { send: Draft; keep: Draft } {
  if (acceptsImages || draft.images.length === 0) return { send: draft, keep: EMPTY };
  const base = imageBase(draft.images);
  return {
    send: {
      ...draft,
      text: remapImageRefs(draft.text, base + draft.images.length, (n) =>
        n > base ? null : n,
      ).trim(),
      images: [],
    },
    keep: {
      text: draft.images.map((_, index) => `#${base + index + 1}`).join(" "),
      images: draft.images,
      files: [],
    },
  };
}

/** 队列或 Ask 留下的图片并入普通草稿，保留已有正文、附件和图片编号。 */
export function retainDraftImages(sessionId: string, images: Attachment[]): void {
  if (images.length === 0) return;
  const composer = useComposer.getState();
  const current = composer.drafts[sessionId] ?? EMPTY;
  const merged = absorbRefs(current, { text: "", images, files: [] });
  composer.restore(sessionId, { ...merged, text: current.text });
}

/** 打包图片与已上传的按路径引用文件；Ask 补充附件与普通消息共用同一协议片段。 */
export function toAttachments(
  images: Attachment[],
  files: ComposerFile[],
  includeNumber = false,
): InputPart[] {
  const parts: InputPart[] = [];
  for (const image of images)
    parts.push({
      type: "image",
      ...(includeNumber && image.number ? { number: image.number } : {}),
      source: image.source,
      ...(image.detail ? { detail: image.detail } : {}),
    });
  for (const file of files)
    if (file.path) parts.push({ type: "file", path: file.path, name: file.name });
  return parts;
}

function originalImageIndex(images: Attachment[], origin: string): number {
  if (!origin.startsWith("draft:")) return -1;
  const id = origin.slice("draft:".length);
  return images.findIndex((image) => image.id === id);
}

/** 批注作为普通正文发送；来源不使用 @ 引用，否则 core 会把整张原图也展开。 */
export function withImageComments(text: string, images: Attachment[]): string {
  const base = imageBase(images);
  for (const [index, image] of images.entries()) {
    if (!image.comment) continue;
    const { origin, name, region, text: body } = image.comment;
    const { x, y, width, height, imageWidth, imageHeight } = region;
    const parent = originalImageIndex(images, origin);
    const source = parent >= 0 ? `#${base + parent + 1}` : JSON.stringify(name);
    const note = `#${base + index + 1} (crop of ${source}, ${imageWidth}×${imageHeight} px, top-left x=${x} y=${y}, width=${width} height=${height}): ${body}`;
    // 文件名和批注里的 @ 也是字面内容，按 core 的引用规则转义。
    text += (text ? "\n" : "") + note.replace(/(\s)@/g, "$1@@");
  }
  return text;
}

/** 发送输入：正文、全部图片（core 按顺序编号对上 `#N`）、已有路径的引用文件。 */
export function toInput(text: string, images: Attachment[], files: ComposerFile[]): InputPart[] {
  const parts: InputPart[] = [];
  text = withImageComments(text, images);
  if (text) parts.push({ type: "text", text });
  parts.push(...toAttachments(images, files, true));
  return parts;
}

export function sameImage(left: ImageSource, right: ImageSource): boolean {
  if ("Url" in left || "Url" in right)
    return "Url" in left && "Url" in right && left.Url === right.Url;
  return (
    left.Base64.media_type === right.Base64.media_type && left.Base64.data === right.Base64.data
  );
}

/**
 * 把另一份内容（队列项、剪贴板）的图片与文件并入草稿，并改写其文本里的引用：
 * 普通图片同内容复用原序号，裁图保留各自的批注，文件同路径复用、重名改名。
 */
export function absorbRefs(base: Draft, extra: Draft, offset = imageBase(base.images)): Draft {
  const previous = imageBase(extra.images);
  const images = [...base.images];
  const imageMap = new Map<number, number>();
  extra.images.forEach((image, index) => {
    const same = image.comment
      ? -1
      : images.findIndex(
          (existing) => !existing.comment && sameImage(existing.source, image.source),
        );
    if (same < 0) images.push({ ...image, id: nanoid(), number: offset + images.length + 1 });
    imageMap.set(index + 1, same < 0 ? images.length : same + 1);
  });
  // 若原图一并取回，选区跟随它的新附件 ID。
  for (let i = base.images.length; i < images.length; i++) {
    const { comment } = images[i];
    if (!comment) continue;
    const parent = originalImageIndex(extra.images, comment.origin);
    const mapped = imageMap.get(parent + 1);
    if (mapped) images[i].comment = { ...comment, origin: `draft:${images[mapped - 1].id}` };
  }
  const files = [...base.files];
  const fileMap = new Map<string, string>();
  for (const file of extra.files) {
    const same = file.path ? files.find((existing) => existing.path === file.path) : undefined;
    const name =
      same?.name ??
      uniqueRefName(
        file.name,
        files.map((existing) => existing.name),
      );
    if (!same) files.push({ ...file, id: nanoid(), name });
    fileMap.set(file.name, name);
  }
  const text = remapFileRefs(
    remapImageRefs(extra.text, previous + extra.images.length, (n) => {
      const local = imageMap.get(n - previous);
      return local ? offset + local : n;
    }),
    extra.files.map((file) => file.name),
    (name) => fileMap.get(name) ?? name,
  );
  const pastes = [...(base.pastes ?? [])];
  const pasteMap = new Map<string, string>();
  for (const paste of extra.pastes ?? []) {
    const id = nanoid();
    pastes.push({ ...paste, id });
    pasteMap.set(paste.id, id);
  }
  return {
    text: text.replace(/\[paste#([\w-]+)\]/g, (token, id: string) => {
      const next = pasteMap.get(id);
      return next ? pasteToken(next) : token;
    }),
    images,
    files,
    pastes,
  };
}
