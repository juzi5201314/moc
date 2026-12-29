import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { authedUrl, clientListeners, initialAccess, wsUrl } from "@/protocol/client";
import { AccessGate } from "./access-gate";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.removeItem("moc-token");
});

it("手动登录仅在验证通过后挂载工作台，重连时令牌失效则重新登录", async () => {
  const request = vi
    .fn()
    .mockResolvedValueOnce(new Response(null, { status: 401 }))
    .mockResolvedValueOnce(Response.json(true))
    .mockResolvedValueOnce(new Response(null, { status: 401 }));
  vi.stubGlobal("fetch", request);
  render(<AccessGate initial={await initialAccess()}>工作台</AccessGate>);
  expect(request).not.toHaveBeenCalled();
  expect(screen.queryByText("工作台")).toBeNull();
  const field = screen.getByLabelText("Token");
  const submit = screen.getByRole("button");
  fireEvent.change(field, { target: { value: "wrong" } });
  fireEvent.click(submit);
  await screen.findByRole("alert");
  expect(localStorage.getItem("moc-token")).toBeNull();
  expect(screen.queryByText("工作台")).toBeNull();

  fireEvent.change(field, { target: { value: "a+b" } });
  fireEvent.click(submit);
  await screen.findByText("工作台");
  expect(localStorage.getItem("moc-token")).toBe("a+b");
  expect(authedUrl("/pty")).toBe("/pty?token=a%2Bb");
  expect(wsUrl("/ws")).toBe(`ws://${location.host}/ws?token=a%2Bb`);

  await waitFor(() => expect(clientListeners.status.size).toBeGreaterThan(0));
  await act(async () => {
    for (const listener of clientListeners.status) listener("offline");
  });
  expect(request).toHaveBeenCalledTimes(3);
  await screen.findByLabelText("Token");
  expect(localStorage.getItem("moc-token")).toBeNull();
  expect(screen.queryByText("工作台")).toBeNull();
});
