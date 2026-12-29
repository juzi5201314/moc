import { afterEach, expect, it, vi } from "vitest";

async function openPage() {
  vi.resetModules();
  return (await import("./tabs")).useTabs;
}

afterEach(() => {
  localStorage.clear();
  vi.unstubAllGlobals();
});

it("升级只恢复旧记录中的当前会话，欢迎页不会变成历史首项", async () => {
  const open = Array.from({ length: 124 }, (_, i) => `ses_${i}`);
  localStorage.setItem("moc-web-tabs", JSON.stringify({ open, active: open[79] }));
  const page = await openPage();
  expect(page.getState()).toMatchObject({ active: open[79], open: [open[79]] });
  page.getState().add("draft-session");
  expect((await openPage()).getState()).toMatchObject({ active: null, open: [] });
});

it("旧记录缺少有效选择时回欢迎页，不猜测历史会话", async () => {
  localStorage.setItem("moc-web-tabs", JSON.stringify({ open: ["old"], active: "missing" }));
  expect((await openPage()).getState().active).toBeNull();
});

it("首次连接采用启动期间的最新选择，重连和旧页后台操作不影响其他页面", async () => {
  const first = await openPage();
  first.getState().add("old");
  const second = await openPage();
  first.getState().add("recent");
  second.getState().finishRestore();
  expect(second.getState().active).toBe("recent");

  first.getState().add("newest");
  second.getState().finishRestore();
  expect(second.getState().active).toBe("recent");
  second.getState().add("background", false);
  second.getState().close("recent");
  expect((await openPage()).getState().active).toBe("newest");
});

it("更新刷新时只恢复本页的活动会话，普通新页面仍跟随上一次选择", async () => {
  vi.stubGlobal("sessionStorage", localStorage);
  const first = await openPage();
  first.getState().add("first");
  const { rememberUpdateSession } = await import("./tabs");
  const second = await openPage();
  second.getState().add("second");
  rememberUpdateSession();
  const reloaded = await openPage();
  reloaded.getState().finishRestore();
  expect(reloaded.getState().active).toBe("first");
  expect((await openPage()).getState().active).toBe("second");
});
