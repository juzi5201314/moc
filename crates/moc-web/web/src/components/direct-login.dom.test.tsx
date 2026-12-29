import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { t } from "@/lib/i18n";
import { randomId } from "@/lib/random-id";
import { uploadSessionFile } from "@/lib/web-api";
import { initialAccess, wsUrl } from "@/protocol/client";
import { AccessGate } from "./access-gate";

vi.mock("@/lib/remote-entry", () => ({ isDirect: true, isRemote: true }));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("只在手机页面可见时申请一次，核对后自动领取；拒绝后由用户重试", async () => {
  vi.useFakeTimers();
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(Response.json("382619"))
    .mockResolvedValueOnce(new Response(null, { status: 403 }))
    .mockResolvedValueOnce(Response.json("123456"))
    .mockResolvedValueOnce(new Response(null, { status: 202 }))
    .mockResolvedValueOnce(Response.json(true));
  vi.stubGlobal("fetch", fetch);
  render(<AccessGate initial="required">工作台</AccessGate>);
  const wait = (ms: number) =>
    act(async () => {
      await vi.advanceTimersByTimeAsync(ms);
    });
  await wait(10);
  expect(fetch).not.toHaveBeenCalled();
  hidden.mockReturnValue(false);
  fireEvent(document, new Event("visibilitychange"));
  await wait(10);
  expect(screen.getByText("382 619")).toBeTruthy();
  await wait(6000);
  expect(screen.getByText(t("direct.denied"))).toBeTruthy();
  expect(fetch).toHaveBeenCalledTimes(2);
  fireEvent.click(screen.getByText(t("direct.request")));
  await wait(3100);
  expect(screen.getByText("工作台")).toBeTruthy();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual([
    "/auth/request",
    "/auth/claim",
    "/auth/request",
    "/auth/claim",
    "/auth/claim",
  ]);
});

it("Direct Token 与私人链接只经 POST 兑换，不传入工作台连接", async () => {
  const request = vi.fn().mockImplementation(() => Promise.resolve(Response.json(true)));
  vi.stubGlobal("fetch", request);
  window.history.replaceState(null, "", "/#token=qr-secret");
  expect(await initialAccess()).toBe("granted");
  expect(location.hash).toBe("");
  expect(request).toHaveBeenCalledWith("/auth", expect.objectContaining({ body: "qr-secret" }));
  render(<AccessGate initial="invalid">工作台</AccessGate>);
  fireEvent.change(screen.getByLabelText("Direct Token"), { target: { value: "direct-secret" } });
  fireEvent.click(screen.getByText(t("login.submit")));
  await waitFor(() => expect(screen.getByText("工作台")).toBeTruthy());
  expect(request).toHaveBeenLastCalledWith(
    "/auth",
    expect.objectContaining({ body: "direct-secret" }),
  );
  expect(wsUrl("/ws")).not.toContain("token");
});

it("普通 HTTP 使用随机字节生成 ID，附件直接 PUT，不访问 subtle 或预查摘要", async () => {
  vi.stubGlobal("crypto", { getRandomValues: crypto.getRandomValues.bind(crypto) });
  expect(randomId()).toMatch(/^[a-f\d]{8}-[a-f\d]{4}-4[a-f\d]{3}-[89ab][a-f\d]{3}-[a-f\d]{12}$/);
  const request = vi.fn().mockResolvedValue(Response.json({ path: "a.txt", size: 1 }));
  vi.stubGlobal("fetch", request);
  const file = new File(["a"], "a.txt");
  expect(await uploadSessionFile("s", file)).toEqual({ path: "a.txt", size: 1 });
  expect(request).toHaveBeenCalledTimes(1);
  expect(request).toHaveBeenCalledWith("/uploads?session_id=s&name=a.txt", {
    method: "PUT",
    body: file,
  });
});
