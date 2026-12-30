import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { RemoteNotice } from "@/components/remote-notice";
import { t } from "@/lib/i18n";
import { clientListeners } from "@/protocol/client";
import { connectRemote, type RemoteStatus, useRemote } from "@/store/remote";
import RemoteDialog from "./remote-dialog";

const status: RemoteStatus = {
  phase: "stopped",
  id: null,
  url: null,
  installed: true,
  origin_url: "http://127.0.0.1:38001",
  platform: "linux",
  standard: false,
  profile: null,
  devices: [],
  pending: [],
  ticket: null,
  error: null,
  direct: {
    enabled: false,
    lan: false,
    listening_lan: false,
    address: null,
    manual: false,
    proxy: null,
    confirmed: false,
    ticket: null,
    devices: [],
    pending: [],
    error: null,
  },
};

const notice = vi.hoisted(() => Object.assign(vi.fn(), { dismiss: vi.fn(), success: vi.fn() }));
vi.mock("sonner", () => ({ toast: notice }));

it("电脑面板和通知都能区分直连与隧道的六位码申请", async () => {
  const fetch = vi.fn().mockImplementation(() => Promise.resolve(Response.json({ started: null })));
  vi.stubGlobal("fetch", fetch);
  const request = {
    id: "tunnel",
    origin: "https://moc.example.org",
    code: "051234",
    name: "Chrome",
  };
  const phone = { ...request, id: "phone", origin: "http://192.168.1.5:7432", code: "123456" };
  const running: RemoteStatus = {
    ...status,
    standard: true,
    phase: "running",
    id: 1,
    url: `${request.origin}/`,
    pending: [request],
  };
  useRemote.setState({
    status: { ...running, direct: { ...status.direct, enabled: true, pending: [phone] } },
  });
  render(
    <>
      <RemoteDialog />
      <RemoteNotice />
    </>,
  );
  expect(screen.getByText("051 234")).toBeTruthy();
  expect(screen.getByText("123 456")).toBeTruthy();
  expect(notice).not.toHaveBeenCalled();
  fireEvent.click(screen.getAllByText(t("approval.deny"))[0]);
  fireEvent.click(screen.getAllByText(t("approval.allow"))[1]);
  await waitFor(() => expect(useRemote.getState().pending).toBeNull());
  expect(fetch.mock.calls.map(([, options]) => JSON.parse(options.body))).toEqual([
    { action: "direct_decide", id: "phone", allow: false },
    { action: "tunnel_decide", id: "tunnel", allow: true },
  ]);
  act(() => useRemote.setState({ open: false, status: { ...running, standard: false } }));
  expect(notice).toHaveBeenLastCalledWith(
    "Quick · 051 234",
    expect.objectContaining({ description: expect.stringContaining(request.origin) }),
  );
  await act(async () => notice.mock.lastCall?.[1].cancel.onClick());
  expect(JSON.parse(fetch.mock.lastCall?.[1].body)).toEqual({
    action: "tunnel_decide",
    id: "tunnel",
    allow: false,
  });
});

it("无连接器时可直连；换端口后丢弃迟到的二维码，确认新地址再复制", async () => {
  let old!: (r: Response) => void;
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  const target = "http://100.97.23.10:8080";
  const credentials = (id: string, address: string | null) =>
    Response.json({
      direct: { id, token: "secret", link: address ? address + "/#token=secret" : null },
    });
  const fetch = vi
    .fn()
    .mockImplementationOnce(
      () =>
        new Promise<Response>((resolve) => {
          old = resolve;
        }),
    )
    .mockResolvedValueOnce(credentials("check", null))
    .mockResolvedValueOnce(Response.json({}))
    .mockResolvedValueOnce(credentials("new", target));
  vi.stubGlobal("fetch", fetch);
  const { sockets, disconnect } = watchRemote();
  const direct = {
    ...status.direct,
    enabled: true,
    ticket: "old",
    address: "http://100.97.23.10:7432",
    confirmed: true,
  };
  const online = { ...status, installed: false };
  try {
    render(<RemoteDialog />);
    act(() => sockets[0].sendStatus({ ...online, direct }));
    const moved = { ...direct, address: target, ticket: "check", confirmed: false };
    act(() => sockets[0].sendStatus({ ...online, direct: moved }));
    await act(async () => old(credentials("old", direct.address)));
    fireEvent.click(await screen.findByText(t("direct.copy_token")));
    expect(writeText).toHaveBeenCalledWith("secret");
    expect(screen.queryByText(t("remote.copy_login"))).toBeNull();
    expect(screen.queryByTitle("QR")).toBeNull();
    fireEvent.click(screen.getByText(t("direct.confirm")));
    expect(JSON.parse(fetch.mock.calls[2][1].body)).toEqual({
      action: "direct_confirm",
      address: target,
    });
    act(() =>
      sockets[0].sendStatus({ ...online, direct: { ...moved, ticket: "new", confirmed: true } }),
    );
    fireEvent.click(await screen.findByText(t("remote.copy_login")));
    expect(writeText).toHaveBeenLastCalledWith(target + "/#token=secret");
    expect(qr).toHaveBeenLastCalledWith(target + "/#token=secret");
    act(() => sockets[0].close());
    expect(useRemote.getState().credentials).toBeNull();
  } finally {
    disconnect?.();
  }
});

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

it("默认 Quick；Standard 复制实际监听地址，保存 Token 须主动勾选", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  const request = vi.fn().mockResolvedValue(Response.json({ started: 1, pairing: null }));
  vi.stubGlobal("fetch", request);
  render(<RemoteDialog />);
  expect(screen.getByText(t("remote.quick"))).toBeTruthy();
  fireEvent.click(screen.getByText("Standard"));
  expect(screen.getByRole("link").getAttribute("href")).toBe(
    "https://dash.cloudflare.com/?to=/:account/tunnels",
  );
  expect(screen.queryByRole("spinbutton")).toBeNull();
  expect(screen.getByText(status.origin_url)).toBeTruthy();
  fireEvent.click(screen.getByText(t("remote.copy_origin")));
  expect(writeText).toHaveBeenCalledWith("http://127.0.0.1:38001");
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
    token: "fixture",
    auto_start: false,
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

function watchRemote() {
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
  const before = new Set(clientListeners.ready);
  const disconnect = connectRemote();
  for (const listener of clientListeners.ready) {
    if (!before.has(listener)) listener({} as Parameters<typeof listener>[0]);
  }
  return { sockets, disconnect };
}

it("Standard 恢复后复制和扫码共用私人链接，重置后自动展示新链接", async () => {
  const url = "https://moc.example.org/";
  const running = { ...status, phase: "running" as const, standard: true, id: 4, url };
  const link = (id: string) => ({ id, link: `${url}#token=${id}-secret`, expires: null });
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  const request = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ started: null, pairing: link("first") }))
    .mockResolvedValueOnce(Response.json({ started: null, pairing: null }))
    .mockResolvedValueOnce(Response.json({ started: null, pairing: link("next") }));
  vi.stubGlobal("fetch", request);
  const { sockets, disconnect } = watchRemote();
  try {
    render(<RemoteDialog />);
    act(() => sockets[0].sendStatus({ ...running, ticket: "first" }));
    fireEvent.click(await screen.findByText(t("remote.copy_login")));
    expect(JSON.parse(request.mock.calls[0][1].body)).toEqual({ action: "pair", id: 4 });
    expect(qr).toHaveBeenCalledWith(link("first").link);
    expect(writeText).toHaveBeenCalledWith(link("first").link);
    expect(screen.getByText(url)).toBeTruthy();
    expect(screen.queryByText(/first-secret/)).toBeNull();
    fireEvent.click(screen.getByText(t("remote.reset_link")));
    expect(JSON.parse(request.mock.calls[1][1].body)).toEqual({ action: "revoke", device: null });
    act(() => sockets[0].sendStatus({ ...running, ticket: "next" }));
    await waitFor(() => expect(qr).toHaveBeenLastCalledWith(link("next").link));
    fireEvent.click(screen.getByText(t("remote.copy_login")));
    expect(writeText).toHaveBeenLastCalledWith(link("next").link);
    act(() => useRemote.getState().setOpen(false));
    expect(useRemote.getState().pairing).toBeNull();
  } finally {
    disconnect?.();
  }
});

it("启动页只申请一次配对，断线重连后不让旧码覆盖其他标签页的新码", async () => {
  vi.useFakeTimers();
  const pairing = { id: "local", link: "https://example.org/#pair=test", expires: 300 };
  const request = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ started: 3, pairing: null }))
    .mockResolvedValueOnce(Response.json({ started: null, pairing }));
  vi.stubGlobal("fetch", request);
  const { sockets, disconnect } = watchRemote();
  try {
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
