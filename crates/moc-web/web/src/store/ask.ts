// Ask 交互态：按 request_id 记录当前题号、各题选项选择、键盘高亮与收起态。
// 自定义补充正文与多模态附件按 `askDraftKey(requestId, questionId)` 隔离存放在 useComposer.drafts，
// 直接复用主输入框的编辑器、图片、草图、上传与 @ 引用能力，且不干扰普通会话草稿。

import { create } from "zustand";
import { expandPastes } from "@/lib/pastes";
import type { AskParams, AskQuestion, AskResult } from "@/protocol/types";
import { askDraftKey, type Draft, toAttachments, useComposer, withImageComments } from "./composer";

export type AskSessionState = {
  /** 当前展示的题目下标。 */
  index: number;
  /** 各题已选中的选项 label 集合（key = question.id）。 */
  selected: Record<string, string[]>;
  /** 各题当前高亮的选项下标（键盘导航与 preview 预览共用）。 */
  highlight: Record<string, number>;
  /** 收起成灰托盘顶部细条，释放下方输入框用于正常发消息/中断。 */
  parked: boolean;
  /** 提交或跳过等待回执期间保留原作答，禁止再次提交。 */
  submitting: boolean;
};

export const EMPTY_ASK_STATE: AskSessionState = {
  index: 0,
  selected: {},
  highlight: {},
  parked: false,
  submitting: false,
};

type AskStoreState = {
  byRequest: Record<string, AskSessionState>;
  setIndex: (requestId: string, index: number) => void;
  setHighlight: (requestId: string, questionId: string, optionIndex: number) => void;
  toggleOption: (requestId: string, question: AskQuestion, label: string) => void;
  setParked: (requestId: string, parked: boolean) => void;
  setSubmitting: (requestId: string, submitting: boolean) => void;
  clearRequest: (requestId: string) => void;
};

export const useAsk = create<AskStoreState>()((set) => ({
  byRequest: {},
  setIndex: (requestId, index) =>
    set((state) => ({
      byRequest: {
        ...state.byRequest,
        [requestId]: { ...(state.byRequest[requestId] ?? EMPTY_ASK_STATE), index },
      },
    })),
  setHighlight: (requestId, questionId, optionIndex) =>
    set((state) => {
      const current = state.byRequest[requestId] ?? EMPTY_ASK_STATE;
      if (current.highlight[questionId] === optionIndex) return {};
      return {
        byRequest: {
          ...state.byRequest,
          [requestId]: {
            ...current,
            highlight: { ...current.highlight, [questionId]: optionIndex },
          },
        },
      };
    }),
  toggleOption: (requestId, question, label) =>
    set((state) => {
      const current = state.byRequest[requestId] ?? EMPTY_ASK_STATE;
      const picked = current.selected[question.id] ?? [];
      const exists = picked.includes(label);
      const next = question.multi
        ? exists
          ? picked.filter((item) => item !== label)
          : [...picked, label]
        : exists
          ? []
          : [label];
      return {
        byRequest: {
          ...state.byRequest,
          [requestId]: {
            ...current,
            selected: { ...current.selected, [question.id]: next },
          },
        },
      };
    }),
  setParked: (requestId, parked) =>
    set((state) => ({
      byRequest: {
        ...state.byRequest,
        [requestId]: { ...(state.byRequest[requestId] ?? EMPTY_ASK_STATE), parked },
      },
    })),
  setSubmitting: (requestId, submitting) =>
    set((state) => ({
      byRequest: {
        ...state.byRequest,
        [requestId]: { ...(state.byRequest[requestId] ?? EMPTY_ASK_STATE), submitting },
      },
    })),
  clearRequest: (requestId) =>
    set((state) => {
      if (!(requestId in state.byRequest)) return {};
      const byRequest = { ...state.byRequest };
      delete byRequest[requestId];
      return { byRequest };
    }),
}));

/** 题目默认高亮下标：优先落在首个推荐项，没有推荐则停在第一项。 */
export function defaultAskHighlight(question: AskQuestion): number {
  const first = question.recommended?.[0];
  if (first !== undefined && first >= 0 && first < question.options.length) return first;
  return 0;
}

/** 某题草稿是否包含自定义文本或附件。 */
export function hasAskDraftContent(draft: Draft | undefined): boolean {
  if (!draft) return false;
  return draft.text.trim().length > 0 || draft.images.length > 0 || draft.files.length > 0;
}

/** 某题是否已作答：至少选中一个选项，或填写了文本/图片/文件附件。 */
export function isQuestionAnswered(
  selected: readonly string[] | undefined,
  draft: Draft | undefined,
): boolean {
  return (selected?.length ?? 0) > 0 || hasAskDraftContent(draft);
}

/** 查找第一道未答题目下标；全部已答返回 -1。 */
export function firstUnansweredIndex(
  request: AskParams,
  selected: Record<string, string[]>,
  drafts: Record<string, Draft>,
): number {
  return request.questions.findIndex(
    (question) =>
      !isQuestionAnswered(
        selected[question.id],
        drafts[askDraftKey(request.request_id, question.id)],
      ),
  );
}

/** 任一题的补充附件是否仍在上传中。 */
export function hasUploadingAskFiles(request: AskParams, drafts: Record<string, Draft>): boolean {
  return request.questions.some((question) =>
    (drafts[askDraftKey(request.request_id, question.id)]?.files ?? []).some(
      (file) => file.uploading || !file.path,
    ),
  );
}

/** 按协议格式组装整单 AskResult。 */
export function buildAskResult(
  request: AskParams,
  selected: Record<string, string[]>,
  drafts: Record<string, Draft>,
): AskResult {
  return {
    answers: request.questions.map((question) => {
      const picked = selected[question.id] ?? [];
      const draft = drafts[askDraftKey(request.request_id, question.id)];
      const text = expandPastes(draft?.text.trim() ?? "", draft?.pastes);
      const custom = draft ? withImageComments(text, draft.images) : text;
      const attachments = draft ? toAttachments(draft.images, draft.files) : [];
      return {
        id: question.id,
        selected: [...picked],
        ...(custom ? { custom } : {}),
        ...(attachments.length > 0 ? { attachments } : {}),
      };
    }),
  };
}

/** 清理一条 Ask 对应的前端 UI 状态与全部按题隔离草稿。 */
export function cleanupAskSession(request: AskParams): void {
  useAsk.getState().clearRequest(request.request_id);
  useComposer
    .getState()
    .deleteDrafts(
      request.questions.map((question) => askDraftKey(request.request_id, question.id)),
    );
}
