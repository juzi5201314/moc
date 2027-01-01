import type { SessionStorage, StorageGroup } from "@/protocol/types";

export const parts = ["history", "attachments", "outputs", "logs"] as const;
export type Part = (typeof parts)[number];
export type Size = Pick<SessionStorage, Part>;
export type SortKey = Part | "total" | "free" | "updated_at_ms";
export const filters = ["all", "large", "30", "90", "cleanable", "protected"] as const;
export type Filter = (typeof filters)[number];
export type ConfirmationRequest = { type: "delete" | "review"; items: SessionStorage[] };
export type Operation =
  | { type: "clean"; groups: StorageGroup[] }
  | { type: "delete"; items: SessionStorage[] }
  | { type: "protect"; item: SessionStorage };

export function bytes(groups: StorageGroup[]) {
  return groups.reduce((sum, group) => sum + group.bytes, 0);
}

export function total(item: Size) {
  return item.history + item.attachments + item.outputs + item.logs;
}

export function available(item: SessionStorage) {
  return !item.busy && !item.protected;
}

export function summarize(items: SessionStorage[]) {
  const size = { history: 0, attachments: 0, outputs: 0, logs: 0 };
  let updated_at_ms = 0;
  let free = 0;
  for (const item of items) {
    for (const key of parts) size[key] += item[key];
    updated_at_ms = Math.max(updated_at_ms, item.updated_at_ms);
    if (available(item)) free += bytes(item.cleanup);
  }
  return { ...size, total: total(size), updated_at_ms, free, items };
}

export function listSessions(
  sessions: SessionStorage[],
  query: string,
  cwd: string | null,
  filter: Filter,
  now: number,
) {
  const term = query.trim().toLowerCase();
  return sessions.filter((item) => {
    if (cwd !== null && item.cwd !== cwd) return false;
    if (term && !`${item.title} ${item.cwd} ${item.id}`.toLowerCase().includes(term)) return false;
    switch (filter) {
      case "large":
        return total(item) > 500 * 1024 ** 2;
      case "30":
      case "90":
        return now - item.updated_at_ms >= Number(filter) * 86_400_000;
      case "cleanable":
        return available(item) && item.cleanup.length > 0;
      case "protected":
        return item.protected;
      default:
        return true;
    }
  });
}

export function rowsFor(
  items: SessionStorage[],
  grouped: boolean,
  sort: SortKey,
  direction: number,
) {
  const groups = new Map<string, SessionStorage[]>();
  for (const item of items) {
    const key = grouped ? item.cwd : item.id;
    const group = groups.get(key);
    if (group) group.push(item);
    else groups.set(key, [item]);
  }
  return Array.from(groups.values(), summarize).sort(
    (a, b) => direction * (a[sort] - b[sort]) || b.total - a.total,
  );
}
