// 不可变快照历史栈（结构共享）：支持 Undo / Redo，上限 100 步。

export type HistoryState<T> = {
  past: T[];
  present: T;
  future: T[];
};

const MAX_HISTORY = 100;

export function createHistory<T>(initial: T): HistoryState<T> {
  return { past: [], present: initial, future: [] };
}

export function pushHistory<T>(state: HistoryState<T>, next: T): HistoryState<T> {
  if (Object.is(state.present, next)) return state;
  const past =
    state.past.length >= MAX_HISTORY
      ? [...state.past.slice(state.past.length - MAX_HISTORY + 1), state.present]
      : [...state.past, state.present];
  return { past, present: next, future: [] };
}

/** 原地替换当前快照而不入栈（用于拖拽过程中的连续高频更新，松手后再真正 commit）。 */
export function replacePresent<T>(state: HistoryState<T>, next: T): HistoryState<T> {
  if (Object.is(state.present, next)) return state;
  return { ...state, present: next };
}

export function undoHistory<T>(state: HistoryState<T>): HistoryState<T> {
  if (state.past.length === 0) return state;
  const previous = state.past[state.past.length - 1];
  return {
    past: state.past.slice(0, -1),
    present: previous,
    future: [state.present, ...state.future],
  };
}

export function redoHistory<T>(state: HistoryState<T>): HistoryState<T> {
  if (state.future.length === 0) return state;
  const next = state.future[0];
  return {
    past: [...state.past, state.present],
    present: next,
    future: state.future.slice(1),
  };
}

export function canUndo<T>(state: HistoryState<T>): boolean {
  return state.past.length > 0;
}

export function canRedo<T>(state: HistoryState<T>): boolean {
  return state.future.length > 0;
}
