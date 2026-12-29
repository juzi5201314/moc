import { afterEach, expect, it, vi } from "vitest";
import { useComposer } from "./composer";
import { browseInputHistory, clearInputHistory, recordInputHistory } from "./input-history";

const storageKey = "moc-web-input-history-v1";
const up = (cwd: string, scope: "global" | "workspace" | "off" = "workspace") =>
  browseInputHistory("session", scope, cwd, "up", 0)?.text;

afterEach(() => {
  vi.restoreAllMocks();
  clearInputHistory();
  useComposer.setState({ drafts: {} });
});

it("范围切换不丢工作区归属，同一文本按最近提交顺序去重，关闭后不再读写", () => {
  recordInputHistory("workspace", "/a", "相同");
  recordInputHistory("workspace", "/b", "相同");
  recordInputHistory("global", "/a", "另一条");
  recordInputHistory("global", "/a", "相同");
  recordInputHistory("workspace", "/b", "B");
  recordInputHistory("off", "/a", "关闭时提交");
  expect(up("/a", "off")).toBeUndefined();
  expect(up("/a/sub")).toBeUndefined();
  expect([up("/a"), up("/a"), up("/a")]).toEqual(["相同", "另一条", undefined]);
  useComposer.getState().clearDraft("session");
  expect([up("/b"), up("/b")]).toEqual(["B", "相同"]);
  useComposer.getState().clearDraft("session");
  expect(Array.from({ length: 4 }, () => up("/a", "global"))).toEqual([
    "B",
    "相同",
    "另一条",
    undefined,
  ]);
  clearInputHistory();
  expect(up("/a")).toBeUndefined();
  expect(useComposer.getState().drafts.session?.text).toBe("");
});

it("全部工作区共用条数与序列化字节预算，超长单条不挤掉已有历史", () => {
  for (let i = 0; i < 205; i++) recordInputHistory("workspace", `/repo-${i}`, `${i}`);
  const stored = () => localStorage.getItem(storageKey) ?? "[]";
  expect(JSON.parse(stored())).toHaveLength(200);
  expect(up("/repo-4")).toBeUndefined();
  const before = stored();
  recordInputHistory("global", "/a", "汉".repeat(11000));
  recordInputHistory("global", "/a", "\n \t");
  expect(stored()).toBe(before);
  for (let i = 0; i < 24; i++) recordInputHistory("global", "/a", `${i}${'汉"'.repeat(6000)}`);
  expect(new TextEncoder().encode(stored()).length).toBeLessThanOrEqual(512 * 1024);
  expect(JSON.parse(stored())).toHaveLength(17);
  expect(up("/a")).toBe(`23${'汉"'.repeat(6000)}`);
});

it("存储损坏时可以重建，其他标签页写入能读回，配额不足不影响本页使用", () => {
  localStorage.setItem(storageKey, "坏数据");
  expect(up("/a")).toBeUndefined();
  recordInputHistory("global", "/a", "重建");
  expect(JSON.parse(localStorage.getItem(storageKey) ?? "[]")).toHaveLength(1);
  localStorage.setItem(storageKey, JSON.stringify([null, { cwd: "/a", text: "外部" }]));
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("Full", "QuotaExceededError");
  });
  recordInputHistory("global", "/a", "本页");
  expect([up("/a"), up("/a")]).toEqual(["本页", "外部"]);
});
