import { cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { AppFrame } from "./AppFrame";

vi.mock("./app-rail", () => ({ AppRail: () => null }));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("仅可视视口收缩时跟随键盘平移，原生缩高、缩放和收起时恢复浏览器布局", () => {
  const viewport = Object.assign(new EventTarget(), { height: 420, offsetTop: 0, scale: 1 });
  vi.stubGlobal("visualViewport", viewport);
  vi.stubGlobal("innerHeight", 820);
  const view = render(<AppFrame main={null} rightbar={null} />);
  const { style } = view.container.firstElementChild as HTMLElement;
  const height = () => style.getPropertyValue("--moc-viewport-height");
  expect(height()).toBe("420px");
  viewport.offsetTop = 86;
  viewport.dispatchEvent(new Event("scroll"));
  expect(style.top).toBe("86px");

  viewport.scale = 2;
  viewport.dispatchEvent(new Event("resize"));
  expect(height()).toBe("");
  expect(style.top).toBe("");
  viewport.scale = 1;
  viewport.offsetTop = 0;
  viewport.dispatchEvent(new Event("resize"));
  expect(height()).toBe("420px");
  window.innerHeight = 420;
  window.dispatchEvent(new Event("resize"));
  expect(height()).toBe("");
  window.innerHeight = 820;
  window.dispatchEvent(new Event("resize"));
  viewport.height = 820;
  viewport.dispatchEvent(new Event("resize"));
  expect(height()).toBe("");

  view.unmount();
  viewport.height = 320;
  viewport.dispatchEvent(new Event("resize"));
  expect(height()).toBe("");
});
