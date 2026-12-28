// 所有工作区共用一份有界的本地记录，最新在前。切换范围只改变召回视图。
import type { WebHistoryScope } from "@/protocol/types";
import { type Draft, useComposer } from "./composer";

const STORAGE_KEY = "moc-web-input-history-v1";
const MAX_ENTRIES = 200;
const MAX_ENTRY_BYTES = 32 * 1024;
const MAX_BYTES = 512 * 1024;
const encoder = new TextEncoder();

type Entry = { cwd: string; text: string; json: string; bytes: number };
let entries: Entry[] = [];
let lastStored: string | null = null;

// 每条只编码一次，预算包括工作目录和 JSON 转义。超长输入整条跳过，不能截成另一条命令。
function makeEntry(cwd: unknown, value: unknown): Entry | undefined {
  if (typeof cwd !== "string" || !cwd || typeof value !== "string") return;
  if (value.length > MAX_ENTRY_BYTES || !value.trim()) return;
  const text = value.replace(/\r\n?/g, "\n");
  const json = JSON.stringify({ cwd, text });
  const bytes = encoder.encode(json).length;
  if (bytes <= MAX_ENTRY_BYTES) return { cwd, text, json, bytes };
}

// 仅在提交或开始翻阅时对照其他标签页的写入。存储不可用时仍可在本页翻阅。
function readEntries(): Entry[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw === lastStored) return entries;
    lastStored = raw;
    entries = [];
    if (!raw || raw.length > MAX_BYTES || encoder.encode(raw).length > MAX_BYTES) return entries;
    const data: unknown = JSON.parse(raw);
    if (!Array.isArray(data)) return entries;
    for (const item of data.slice(0, MAX_ENTRIES)) {
      const entry = makeEntry(item?.cwd, item?.text);
      if (entry) entries.push(entry);
    }
  } catch {
    // 损坏的记录不参与召回，下一次提交重写。
  }
  return entries;
}

export function recordInputHistory(scope: WebHistoryScope, cwd: string | undefined, text: string) {
  if (scope === "off") return;
  const entry = makeEntry(cwd, text);
  if (!entry) return;

  const next = [entry];
  let bytes = entry.bytes + 2; // 数组括号
  for (const old of readEntries()) {
    if (old.cwd === entry.cwd && old.text === entry.text) continue;
    bytes += old.bytes + 1; // 逗号
    if (bytes > MAX_BYTES) break;
    next.push(old);
    if (next.length === MAX_ENTRIES) break;
  }
  entries = next;
  const raw = `[${next.map((item) => item.json).join(",")}]`;
  try {
    localStorage.setItem(STORAGE_KEY, raw);
    lastStored = raw;
  } catch {
    // 达到站点配额不应阻止发送。
  }
}

type Browse = {
  texts: string[];
  index: number;
  draft: Draft | undefined;
  caret: number;
};

// 只给翻阅中的临时草稿挂游标。编辑、发送、外部替换都会产生新草稿，自然退出翻阅；
// 不把游标或原草稿复制到发送内容、撤销记录或 IndexedDB 中。
const previews = new WeakMap<Draft, Browse>();

export function draftBeforePreview(draft: Draft | undefined): Draft | undefined {
  const browse = draft && previews.get(draft);
  return browse ? browse.draft : draft;
}

export function cancelInputHistory(key: string) {
  const composer = useComposer.getState();
  const current = composer.drafts[key];
  const browse = current && previews.get(current);
  if (!browse) return;
  if (browse.draft) composer.restore(key, browse.draft);
  else composer.deleteDrafts([key]);
  return { text: browse.draft?.text ?? "", caret: browse.caret };
}

export function browseInputHistory(
  key: string,
  scope: WebHistoryScope,
  cwd: string | undefined,
  direction: "up" | "down",
  caret: number,
) {
  if (scope === "off" || !cwd) return;
  const composer = useComposer.getState();
  const draft = composer.drafts[key];
  let browse = draft && previews.get(draft);
  if (!browse) {
    if (direction === "down") return;
    const visible = readEntries().filter((item) => scope === "global" || item.cwd === cwd);
    const texts = [...new Set(visible.map((item) => item.text))];
    browse = { texts, index: -1, draft, caret };
  }
  const index = browse.index + (direction === "up" ? 1 : -1);
  if (index < 0) return cancelInputHistory(key);
  const text = browse.texts[index];
  if (text === undefined) return;
  const preview: Draft = { text, images: [], files: [] };
  previews.set(preview, { ...browse, index });
  composer.restore(key, preview);
  return { text, caret: text.length };
}

function resetHistory() {
  for (const key of Object.keys(useComposer.getState().drafts)) cancelInputHistory(key);
  entries = [];
  lastStored = null;
}

export function clearInputHistory(): boolean {
  resetHistory();
  try {
    localStorage.removeItem(STORAGE_KEY);
    return true;
  } catch {
    return false;
  }
}

if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if ((event.key === STORAGE_KEY || event.key === null) && event.newValue === null)
      resetHistory();
  });
}
