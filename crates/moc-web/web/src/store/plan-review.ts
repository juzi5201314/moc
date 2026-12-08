// 计划审阅草稿状态：按 (sessionId, planId) 暂存行内批注、整体修订意见与未保存编辑器。
// 避免在右侧工作台切换查看源码/Diff 标签或收起面板时丢失审阅进度。

import { create } from "zustand";
import type { PlanAnnotation } from "@/protocol/types";

export type PlanDraftEditor = {
  /** 正在编辑的已有草稿 id；`undefined` 表示新建。 */
  id?: string;
  startLine: number;
  endLine: number;
  quote: string;
  body: string;
  /** 递增序号，用于同一编辑器切到新锚点时主动重聚焦。 */
  nonce: number;
};

export type PlanReviewDraft = {
  annotations: PlanAnnotation[];
  overallNote: string;
  overallOpen: boolean;
  editor: PlanDraftEditor | null;
};

export const EMPTY_PLAN_DRAFT: PlanReviewDraft = {
  annotations: [],
  overallNote: "",
  overallOpen: false,
  editor: null,
};

export function planDraftKey(sessionId: string, planId: string): string {
  return `${sessionId}\n${planId}`;
}

type PlanReviewStore = {
  byKey: Record<string, PlanReviewDraft>;
  saveAnnotation: (sessionId: string, planId: string, annotation: PlanAnnotation) => void;
  removeAnnotation: (sessionId: string, planId: string, annotationId: string) => void;
  setOverallNote: (sessionId: string, planId: string, note: string) => void;
  setOverallOpen: (sessionId: string, planId: string, open: boolean) => void;
  openEditor: (sessionId: string, planId: string, editor: Omit<PlanDraftEditor, "nonce">) => void;
  patchEditorBody: (sessionId: string, planId: string, body: string) => void;
  closeEditor: (sessionId: string, planId: string) => void;
  clearPlanDraft: (sessionId: string, planId: string) => void;
  dropSession: (sessionId: string) => void;
};

function isEmptyDraft(draft: PlanReviewDraft): boolean {
  return (
    draft.annotations.length === 0 &&
    draft.overallNote.length === 0 &&
    !draft.overallOpen &&
    draft.editor === null
  );
}

export const usePlanReview = create<PlanReviewStore>()((set) => {
  const update = (
    sessionId: string,
    planId: string,
    recipe: (current: PlanReviewDraft) => PlanReviewDraft,
  ) => {
    const key = planDraftKey(sessionId, planId);
    set((state) => {
      const current = state.byKey[key] ?? EMPTY_PLAN_DRAFT;
      const next = recipe(current);
      if (isEmptyDraft(next)) {
        if (!(key in state.byKey)) return state;
        const { [key]: _removed, ...rest } = state.byKey;
        return { byKey: rest };
      }
      return { byKey: { ...state.byKey, [key]: next } };
    });
  };

  return {
    byKey: {},

    saveAnnotation: (sessionId, planId, annotation) =>
      update(sessionId, planId, (current) => {
        const exists = current.annotations.some((item) => item.id === annotation.id);
        const annotations = exists
          ? current.annotations.map((item) => (item.id === annotation.id ? annotation : item))
          : [...current.annotations, annotation];
        return { ...current, annotations, editor: null };
      }),

    removeAnnotation: (sessionId, planId, annotationId) =>
      update(sessionId, planId, (current) => ({
        ...current,
        annotations: current.annotations.filter((item) => item.id !== annotationId),
        editor: current.editor?.id === annotationId ? null : current.editor,
      })),

    setOverallNote: (sessionId, planId, overallNote) =>
      update(sessionId, planId, (current) => ({ ...current, overallNote })),

    setOverallOpen: (sessionId, planId, overallOpen) =>
      update(sessionId, planId, (current) => ({ ...current, overallOpen })),

    openEditor: (sessionId, planId, editor) =>
      update(sessionId, planId, (current) => ({
        ...current,
        editor: { ...editor, nonce: (current.editor?.nonce ?? 0) + 1 },
      })),

    patchEditorBody: (sessionId, planId, body) =>
      update(sessionId, planId, (current) =>
        current.editor ? { ...current, editor: { ...current.editor, body } } : current,
      ),

    closeEditor: (sessionId, planId) =>
      update(sessionId, planId, (current) => ({ ...current, editor: null })),

    clearPlanDraft: (sessionId, planId) => {
      const key = planDraftKey(sessionId, planId);
      set((state) => {
        if (!(key in state.byKey)) return state;
        const { [key]: _removed, ...rest } = state.byKey;
        return { byKey: rest };
      });
    },

    dropSession: (sessionId) => {
      const prefix = `${sessionId}\n`;
      set((state) => {
        let changed = false;
        const next: Record<string, PlanReviewDraft> = {};
        for (const [key, value] of Object.entries(state.byKey)) {
          if (key.startsWith(prefix)) changed = true;
          else next[key] = value;
        }
        return changed ? { byKey: next } : state;
      });
    },
  };
});

export function selectPlanDraft(
  state: PlanReviewStore,
  sessionId: string,
  planId: string,
): PlanReviewDraft {
  return state.byKey[planDraftKey(sessionId, planId)] ?? EMPTY_PLAN_DRAFT;
}

export function selectPlanDraftCount(
  state: PlanReviewStore,
  sessionId: string,
  planId: string,
): number {
  const draft = state.byKey[planDraftKey(sessionId, planId)];
  if (!draft) return 0;
  return draft.annotations.length + (draft.overallNote.trim().length > 0 ? 1 : 0);
}

export function dropSessionPlanDrafts(sessionId: string): void {
  usePlanReview.getState().dropSession(sessionId);
}
