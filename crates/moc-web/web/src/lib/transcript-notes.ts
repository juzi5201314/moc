// 便签只存在于浏览器。换页时仅保留便签和前后块的身份，不保留已移出窗口的工具输出。
import type { Block, NoteBlock, SessionView } from "./transcript-model";

export type NoteAnchor = { userId?: string; after?: string; before?: string };

/** 按持久身份索引块；尾注绑定上一条可恢复内容，临时提示不占位置。 */
function anchorIds(blocks: readonly Block[]): (string | undefined)[] {
  const seen = new Map<string, number>();
  let last: string | undefined;
  return blocks.map((block) => {
    let key: string | undefined;
    if ("sourceId" in block && block.sourceId) {
      key = `source:${block.sourceId}`;
    } else if ((block.kind === "tool" || block.kind === "bash") && block.toolCallId) {
      key = `call:${block.toolCallId}`;
    } else if ("entryId" in block && block.entryId) {
      const base = `${block.kind}:${block.entryId}`;
      const ordinal = seen.get(base) ?? 0;
      seen.set(base, ordinal + 1);
      key = `${base}:${ordinal}`;
    } else if (block.kind === "plan") {
      key = `plan:${block.planId}:${block.version}`;
    } else if (block.kind === "footer" && last) {
      return `footer:${last}`;
    }
    if (key) last = key;
    return key;
  });
}

/** 在工作段被历史摘要替换前记下边界。摘要未展开时不以临时邻居覆盖原来的锚点。 */
function anchoredNotes(blocks: readonly Block[]): NoteBlock[] {
  if (!blocks.some((block) => block.kind === "note")) return [];
  const ids = anchorIds(blocks);
  const notes: NoteBlock[] = [];
  let userId: string | undefined;
  let after: string | undefined;
  let next = 0;
  for (const [index, block] of blocks.entries()) {
    if (block.kind === "user") userId = block.entryId;
    if (block.kind === "bash") userId = undefined;
    if (ids[index]) after = ids[index];
    if (block.kind !== "note") continue;
    next = Math.max(next, index + 1);
    while (next < ids.length && !ids[next]) next++;
    if (block.anchor) notes.push(block);
    else notes.push({ ...block, anchor: { userId, after, before: ids[next] } });
  }
  return notes;
}

/** 先按前驱定位，前驱已撤回时依次使用后继和所属提问；同一位置的便签保持触发顺序。 */
export function insertNotes(blocks: Block[], notes: readonly NoteBlock[]): Block[] {
  if (!notes.length) return blocks;
  const indexOf = new Map<string, number>();
  const users = new Map<string, number>();
  const ids = anchorIds(blocks);
  let lastUser = -1;
  for (const [index, block] of blocks.entries()) {
    const key = ids[index];
    if (key) indexOf.set(key, index);
    if (block.kind === "user") {
      lastUser = index;
      if (block.entryId) users.set(block.entryId, index);
    }
  }
  const merged: Block[] = [];
  let cursor = 0;
  for (const note of notes) {
    const { after, before, userId } = note.anchor ?? {};
    const prev = after ? indexOf.get(after) : undefined;
    const next = before ? indexOf.get(before) : undefined;
    const user = userId ? users.get(userId) : undefined;
    const fallback = user === undefined ? blocks.length : user + 1;
    const at = prev === undefined ? (next ?? fallback) : Math.min(prev + 1, next ?? blocks.length);
    while (cursor < at) merged.push(blocks[cursor++]);
    merged.push(note.open === undefined && at <= lastUser ? { ...note, open: false } : note);
  }
  while (cursor < blocks.length) merged.push(blocks[cursor++]);
  return merged;
}

export function mergeLocalNotes(previous: readonly Block[], blocks: Block[]): Block[] {
  return insertNotes(blocks, anchoredNotes(previous));
}

/** 换页与重新附着共用一套迁移规则；未移入历史的便签仍属于实时窗口。 */
export function archiveNotes(
  view: SessionView,
  previous: readonly Block[],
  earlier?: ReadonlySet<string>,
): NoteBlock[] {
  const local: NoteBlock[] = [];
  for (const note of anchoredNotes(previous)) {
    const userId = note.anchor?.userId;
    if (userId && (!earlier || earlier.has(userId))) {
      view.historyNotes ??= {};
      view.historyNotes[userId] ??= [];
      view.historyNotes[userId].push(note);
    } else local.push(note);
  }
  return local;
}

export function restoreNotes(view: SessionView, previous: readonly Block[]): void {
  const returning = pageNotes(view.blocks, view.historyNotes);
  for (const note of returning) {
    const id = note.anchor?.userId;
    if (id && view.historyNotes) delete view.historyNotes[id];
  }
  if (!returning.length && !view.historyWindow) {
    view.blocks = mergeLocalNotes(previous, view.blocks);
    return;
  }
  const earlier = new Set<string>();
  if (previous.some((block) => block.kind === "note")) {
    for (const item of view.historyWindow?.outline ?? []) earlier.add(item.entry_id);
  }
  const local = archiveNotes(view, previous, earlier);
  view.blocks = insertNotes(view.blocks, returning.concat(local));
}

/** 历史页只取属于这一页的便签，不把未加载的其它轮次混入首尾。 */
export function pageNotes(blocks: Block[], history: SessionView["historyNotes"]): NoteBlock[] {
  const notes: NoteBlock[] = [];
  if (!history) return notes;
  for (const block of blocks) {
    if (block.kind === "user" && block.entryId && history[block.entryId]) {
      notes.push(...history[block.entryId]);
    }
  }
  return notes;
}

/** 便签结果和折叠状态都更新同一份本地数据，换页不影响仍在途的命令。 */
export function findNote(view: SessionView, id: string): NoteBlock | undefined {
  const block = view.blocks.find((item) => item.id === id);
  if (block?.kind === "note") return block;
  for (const notes of Object.values(view.historyNotes ?? {})) {
    const note = notes.find((item) => item.id === id);
    if (note) return note;
  }
}
