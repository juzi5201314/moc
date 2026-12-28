import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { t } from "@/lib/i18n";
import { clientListeners } from "@/protocol/client";
import { connectRemote, type RemoteStatus, useRemote } from "@/store/remote";
import RemoteDialog from "./remote-dialog";

const status: RemoteStatus = {
  phase: "stopped",
  id: null,
  url: null,
  installed: true,
  platform: "linux",
  standard: false,
  profile: null,
  devices: [],
  ticket: null,
  error: null,
};

const qr = vi.hoisted(() => vi.fn());
vi.mock("qrcode.react", () => ({
  QRCodeSVG: ({ value }: { value: string }) => {
    qr(value);
    return (
      <svg>
        <title>QR</title>
      </svg>
    );
  },
}));

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  useRemote.setState({ ...useRemote.getInitialState(), status, open: true, connected: true });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("默认 Quick；固定域名面板直达仪表板，保存 Token 须主动勾选", async () => {
  const request = vi.fn().mockResolvedValue(Response.json({ started: 1, pairing: null }));
  vi.stubGlobal("fetch", request);
  render(<RemoteDialog />);
  expect(screen.getByText(t("remote.quick"))).toBeTruthy();
  fireEvent.click(screen.getByText("Standard"));
  expect(screen.getByRole("link").getAttribute("href")).toBe(
    "https://dash.cloudflare.com/?to=/:account/tunnels",
  );
  expect(screen.getByText("http://127.0.0.1:7433")).toBeTruthy();
  expect(screen.getByRole("checkbox").getAttribute("aria-checked")).toBe("false");
  fireEvent.change(screen.getByLabelText(t("remote.domain")), {
    target: { value: "moc.example.org" },
  });
  fireEvent.change(screen.getByLabelText("Tunnel Token"), { target: { value: "fixture" } });
  fireEvent.click(screen.getByText("Start"));
  await waitFor(() => expect(useRemote.getState().started).toBe(1));
  expect(JSON.parse(request.mock.calls[0][1].body)).toEqual({
    action: "start_standard",
    domain: "moc.example.org",
    port: 7433,
    token: "fixture",
    remember: false,
  });
});

it("二维码和复制配对链接共用单次凭据，失效后只留下收藏地址和重新生成入口", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  const url = "https://demo.trycloudflare.com/";
  const link = `${url}#pair=private`;
  const running = { ...status, phase: "running" as const, url, id: 2, ticket: "new" };
  useRemote.setState({
    status: running,
    pairing: { id: "new", link, expires: Date.now() / 1000 + 300 },
  });
  render(<RemoteDialog />);
  expect(qr).toHaveBeenCalledWith(link);
  fireEvent.click(screen.getByText(t("remote.copy_pair")));
  expect(writeText).toHaveBeenCalledWith(link);
  act(() => useRemote.setState({ status: { ...running, ticket: null } }));
  expect(screen.queryByText(t("remote.copy_pair"))).toBeNull();
  expect(screen.getByText(t("remote.generate"))).toBeTruthy();
  expect(screen.getByText(url)).toBeTruthy();
});

it("启动页只申请一次配对，断线重连后不让旧码覆盖其他标签页的新码", async () => {
  const sockets: FakeSocket[] = [];
  class FakeSocket {
    constructor() {
      sockets.push(this);
    }
    onmessage!: (event: { data: string }) => void;
    onclose!: () => void;
    close() {
      this.onclose();
    }
    sendStatus(next: RemoteStatus) {
      this.onmessage({ data: JSON.stringify(next) });
    }
  }
  vi.stubGlobal("WebSocket", FakeSocket);
  vi.useFakeTimers();
  const pairing = { id: "local", link: "https://example.org/#pair=test", expires: 300 };
  const request = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ started: 3, pairing: null }))
    .mockResolvedValueOnce(Response.json({ started: null, pairing }));
  vi.stubGlobal("fetch", request);
  const before = new Set(clientListeners.ready);
  const disconnect = connectRemote();
  try {
    for (const listener of clientListeners.ready) {
      if (!before.has(listener)) listener({} as Parameters<typeof listener>[0]);
    }
    await useRemote.getState().act({ action: "start_quick" });
    const running = { ...status, id: 3, phase: "running" as const, url: "https://example.org/" };
    sockets[0].sendStatus(running);
    await vi.advanceTimersByTimeAsync(0);
    sockets[0].sendStatus({ ...running, ticket: pairing.id });
    expect(useRemote.getState().pairing?.link).toBe(pairing.link);
    useRemote.getState().setOpen(false);
    sockets[0].close();
    expect(useRemote.getState().connected).toBe(false);
    await vi.advanceTimersByTimeAsync(500);
    sockets[1].sendStatus({ ...running, ticket: "another-tab" });
    expect(useRemote.getState().pairing).toBeNull();
    expect(request).toHaveBeenCalledTimes(2);
  } finally {
    disconnect?.();
    vi.useRealTimers();
  }
});
