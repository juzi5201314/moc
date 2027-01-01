import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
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
  route: null,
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
  const directHeading = screen.getByRole("heading", { name: "Direct" });
  expect(screen.getAllByRole("alert")).toHaveLength(2);
  for (const alert of screen.getAllByRole("alert")) {
    expect(
      alert.compareDocumentPosition(directHeading) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  }
  expect(screen.getByText("Chrome · Direct")).toBeTruthy();
  expect(screen.getByText("Chrome · Standard")).toBeTruthy();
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
      direct: { id, token: "secret", link: address ? `${address}/#token=secret` : null },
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
    expect(screen.queryByText(t("remote.scan"))).toBeNull();
    expect(screen.queryByText(t("remote.copy_address"))).toBeNull();
    fireEvent.click(screen.getByText(t("direct.confirm")));
    expect(JSON.parse(fetch.mock.calls[2][1].body)).toEqual({
      action: "direct_confirm",
      address: target,
    });
    act(() =>
      sockets[0].sendStatus({ ...online, direct: { ...moved, ticket: "new", confirmed: true } }),
    );
    expect(qr).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText(t("remote.scan")));
    fireEvent.click(await screen.findByText(t("remote.copy_login")));
    expect(writeText).toHaveBeenLastCalledWith(`${target}/#token=secret`);
    expect(qr).toHaveBeenLastCalledWith(`${target}/#token=secret`);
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
  qr.mockClear();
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

it("Standard 先用 Token 连接，添加路由后验证，失败时可在同一条隧道修改域名", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  const request = vi.fn().mockImplementation(async () => Response.json({ started: null }));
  request.mockResolvedValueOnce(Response.json({ started: 1 }));
  vi.stubGlobal("fetch", request);
  const { sockets, disconnect } = watchRemote();
  const connected = { ...status, standard: true, id: 1 };
  const send = (next: RemoteStatus) => act(() => sockets[0].sendStatus(next));
  const route = { domain: "wrong.example.org", auto_start: true };
  try {
    render(<RemoteDialog />);
    expect(screen.getByText(t("remote.quick"))).toBeTruthy();
    fireEvent.click(screen.getByText("Standard"));
    expect(screen.getByRole("link").getAttribute("href")).toBe(
      "https://dash.cloudflare.com/?to=/:account/tunnels",
    );
    expect(screen.queryByRole("spinbutton")).toBeNull();
    expect(screen.queryByLabelText(t("remote.domain"))).toBeNull();
    expect(screen.queryByText(status.origin_url)).toBeNull();
    fireEvent.change(screen.getByLabelText("Tunnel Token"), { target: { value: "fixture" } });
    await act(async () => fireEvent.click(screen.getByText(t("remote.connect"))));
    expect(useRemote.getState().started).toBe(1);
    expect(JSON.parse(request.mock.calls[0][1].body)).toEqual({
      action: "start_standard",
      token: "fixture",
    });
    send({ ...connected, phase: "starting" });
    expect(screen.queryByLabelText(t("remote.domain"))).toBeNull();
    send({ ...connected, phase: "awaiting_route" });
    expect(screen.queryByLabelText("Tunnel Token")).toBeNull();
    expect(screen.getByText(status.origin_url)).toBeTruthy();
    fireEvent.click(screen.getByText(t("remote.copy_origin")));
    expect(writeText).toHaveBeenCalledWith("http://127.0.0.1:38001");
    expect(screen.getByRole("checkbox").getAttribute("aria-checked")).toBe("false");
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.change(screen.getByLabelText(t("remote.domain")), {
      target: { value: route.domain },
    });
    await act(async () => fireEvent.click(screen.getByText(t("remote.verify"))));
    send({ ...connected, phase: "verifying", route });
    expect(screen.getByText(t("remote.verify")).hasAttribute("disabled")).toBe(true);
    expect(screen.queryByText(t("remote.scan"))).toBeNull();
    send({ ...connected, phase: "awaiting_route", route, error: "origin" });
    expect(screen.getByText(t("remote.error.origin"))).toBeTruthy();
    expect(screen.getByDisplayValue(route.domain)).toBeTruthy();
    expect(screen.getByRole("checkbox").getAttribute("aria-checked")).toBe("true");
    fireEvent.change(screen.getByLabelText(t("remote.domain")), {
      target: { value: "moc.example.org" },
    });
    await act(async () => fireEvent.click(screen.getByText(t("remote.verify"))));
    expect(request.mock.calls.slice(1).map(([, options]) => JSON.parse(options.body))).toEqual([
      { action: "verify_standard", id: 1, ...route },
      { action: "verify_standard", id: 1, ...route, domain: "moc.example.org" },
    ]);
    send({ ...connected, phase: "running", url: "https://moc.example.org/" });
    expect(screen.getByText(t("remote.scan"))).toBeTruthy();
    expect(screen.queryByText(t("remote.verify"))).toBeNull();
  } finally {
    disconnect?.();
  }
});

it("已配置的 Standard 可直接启动，也可换用新的 Tunnel Token", async () => {
  const request = vi.fn().mockImplementation(async () => Response.json({ started: 2 }));
  vi.stubGlobal("fetch", request);
  const profile = { domain: "demo.example.org", auto_start: true };
  useRemote.setState({ status: { ...status, profile } });
  render(<RemoteDialog />);
  expect(screen.getByDisplayValue(profile.domain)).toBeTruthy();
  fireEvent.click(screen.getByText(t("remote.change_tunnel")));
  expect(screen.getByLabelText("Tunnel Token")).toBeTruthy();
  expect(screen.queryByDisplayValue(profile.domain)).toBeNull();
  fireEvent.click(screen.getByText(t("remote.use_saved")));
  await act(async () => fireEvent.click(screen.getByText(t("remote.start"))));
  expect(JSON.parse(request.mock.calls[0][1].body)).toEqual({
    action: "start_standard",
    ...profile,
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
  expect(qr).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText(t("remote.copy_address")));
  expect(writeText).toHaveBeenLastCalledWith(url);
  fireEvent.click(screen.getByText(t("remote.scan")));
  expect(qr).toHaveBeenCalledWith(link);
  fireEvent.click(screen.getByText(t("remote.copy_pair")));
  expect(writeText).toHaveBeenCalledWith(link);
  act(() => useRemote.setState({ status: { ...running, ticket: null } }));
  expect(screen.queryByText(t("remote.copy_pair"))).toBeNull();
  expect(screen.queryByTitle("QR")).toBeNull();
  expect(screen.getByText(t("remote.generate"))).toBeTruthy();
  act(() => useRemote.setState({ status: { ...running, ticket: "other-tab" } }));
  fireEvent.click(screen.getByText(t("remote.generate")));
  expect(screen.getByRole("alertdialog").textContent).toContain(t("remote.replace_pair"));
  fireEvent.click(screen.getByText(t("common.cancel")));
  expect(screen.queryByTitle("QR")).toBeNull();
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

it("Standard 扫码和复制共用私人链接，确认重置后重新展开只显示新链接", async () => {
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
    expect(qr).not.toHaveBeenCalled();
    expect(screen.queryByText(t("remote.reset_link"))).toBeNull();
    fireEvent.click(screen.getByText(t("remote.scan")));
    fireEvent.click(await screen.findByText(t("remote.copy_login")));
    expect(JSON.parse(request.mock.calls[0][1].body)).toEqual({ action: "pair", id: 4 });
    expect(qr).toHaveBeenCalledWith(link("first").link);
    expect(writeText).toHaveBeenCalledWith(link("first").link);
    expect(screen.getByText(url)).toBeTruthy();
    expect(screen.queryByText(/first-secret/)).toBeNull();
    fireEvent.click(screen.getByLabelText(t("remote.settings", { name: "Cloudflare" })));
    expect(screen.queryByTitle("QR")).toBeNull();
    fireEvent.click(screen.getByText(t("remote.reset_link")));
    expect(screen.getByRole("alertdialog").textContent).toContain(t("remote.reset_help"));
    expect(request).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByText(t("common.confirm")));
    expect(JSON.parse(request.mock.calls[1][1].body)).toEqual({ action: "revoke", device: null });
    act(() => sockets[0].sendStatus({ ...running, ticket: "next" }));
    expect(screen.queryByTitle("QR")).toBeNull();
    fireEvent.click(screen.getByText(t("remote.scan")));
    await waitFor(() => expect(qr).toHaveBeenLastCalledWith(link("next").link));
    fireEvent.click(screen.getByText(t("remote.copy_login")));
    expect(writeText).toHaveBeenLastCalledWith(link("next").link);
    act(() => useRemote.getState().setOpen(false));
    expect(useRemote.getState().pairing).toBeNull();
    expect(useRemote.getState().panel).toBeNull();
  } finally {
    disconnect?.();
  }
});

it("双入口默认只显示普通地址，展开扫码或网络设置时隐藏另一入口的凭据", () => {
  const address = "http://192.168.1.10:38001";
  const url = "https://moc.example.org/";
  const direct = { ...status.direct, address, enabled: true, confirmed: true, ticket: "direct" };
  const credentials = { id: "direct", token: "token", link: `${address}/#token=token` };
  const pairing = { id: "tunnel", link: `${url}#token=tunnel`, expires: null };
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  const current: RemoteStatus = {
    ...status,
    direct,
    phase: "running",
    standard: true,
    id: 4,
    url,
    ticket: pairing.id,
  };
  useRemote.setState({
    status: current,
    credentials,
    pairing,
  });
  render(<RemoteDialog />);
  const local = within(screen.getByRole("region", { name: "Direct" }));
  const tunnel = within(screen.getByRole("region", { name: "Cloudflare" }));
  expect(qr).not.toHaveBeenCalled();
  expect(screen.queryByText(t("direct.copy_token"))).toBeNull();
  expect(screen.queryByText(t("remote.copy_login"))).toBeNull();
  fireEvent.click(local.getByText(t("remote.copy_address")));
  fireEvent.click(tunnel.getByText(t("remote.copy_address")));
  expect(writeText.mock.calls).toEqual([[address], [url]]);
  fireEvent.click(local.getByText(t("remote.scan")));
  expect(qr).toHaveBeenLastCalledWith(credentials.link);
  fireEvent.click(local.getByText(t("direct.copy_token")));
  expect(writeText).toHaveBeenLastCalledWith(credentials.token);
  fireEvent.click(tunnel.getByText(t("remote.scan")));
  expect(local.queryByTitle("QR")).toBeNull();
  expect(qr).toHaveBeenLastCalledWith(pairing.link);
  fireEvent.click(local.getByLabelText(t("remote.settings", { name: "Direct" })));
  expect(screen.queryByTitle("QR")).toBeNull();
  expect(local.getByLabelText(t("direct.address"))).toBeTruthy();
  expect(local.getByText("127.0.0.1:38001")).toBeTruthy();
  act(() => useRemote.setState({ directFailure: "bind" }));
  expect(local.getByText(t("remote.error.bind"))).toBeTruthy();
  act(() =>
    useRemote.setState({
      directFailure: null,
      status: { ...current, direct: { ...direct, lan: true, listening_lan: true } },
    }),
  );
  expect(local.getByText("0.0.0.0:38001")).toBeTruthy();
  fireEvent.click(local.getByText(t("direct.reset")));
  expect(screen.getByRole("alertdialog").textContent).toContain(t("direct.reset_help"));
  fireEvent.click(screen.getByText(t("common.cancel")));
  expect(screen.queryByRole("alertdialog")).toBeNull();
});

it("同名设备合并展示，撤销前按入口确认且只操作选中的设备", async () => {
  const fetch = vi.fn().mockImplementation(async () => Response.json({ started: null }));
  vi.stubGlobal("fetch", fetch);
  const phone = { id: "local", name: "Phone", remembered: true, last_used: Date.now() / 1000 };
  useRemote.setState({
    status: {
      ...status,
      direct: { ...status.direct, devices: [phone] },
      devices: [
        { ...phone, id: "saved" },
        { ...phone, id: "temporary", remembered: false },
      ],
    },
  });
  render(<RemoteDialog />);
  expect(screen.getByText(t("remote.devices"))).toBeTruthy();
  expect(screen.getByText("3")).toBeTruthy();
  for (const [index, mode] of ["Direct", "Standard", "Quick"].entries()) {
    fireEvent.click(screen.getAllByText(t("remote.revoke"))[index]);
    const dialog = within(screen.getByRole("alertdialog"));
    expect(dialog.getByText(t("remote.revoke_title", { mode, name: phone.name }))).toBeTruthy();
    expect(fetch).toHaveBeenCalledTimes(index);
    await act(async () => fireEvent.click(dialog.getByText(t("common.confirm"))));
  }
  expect(fetch.mock.calls.map(([, options]) => JSON.parse(options.body))).toEqual([
    { action: "direct_revoke", device: "local" },
    { action: "revoke", device: "saved" },
    { action: "revoke", device: "temporary" },
  ]);
});

it("停止 Quick 和清除配置都需确认，切换隧道收起扫码区域", async () => {
  const request = vi.fn().mockImplementation(async () => Response.json({ started: null }));
  vi.stubGlobal("fetch", request);
  const { sockets, disconnect } = watchRemote();
  const running = { ...status, phase: "running" as const, id: 1, url: "https://demo.example.org/" };
  try {
    render(<RemoteDialog />);
    act(() => sockets[0].sendStatus(running));
    fireEvent.click(screen.getByText(t("remote.scan")));
    expect(screen.getByText(t("remote.generate"))).toBeTruthy();
    act(() => sockets[0].sendStatus({ ...running, id: 2 }));
    expect(screen.queryByText(t("remote.generate"))).toBeNull();
    fireEvent.click(screen.getByText(t("remote.stop")));
    expect(screen.getByRole("alertdialog").textContent).toContain(t("remote.stop_quick"));
    expect(request).not.toHaveBeenCalled();
    await act(async () => fireEvent.click(screen.getByText(t("common.confirm"))));
    act(() =>
      sockets[0].sendStatus({
        ...status,
        profile: { domain: "demo.example.org", auto_start: false },
      }),
    );
    fireEvent.click(screen.getByLabelText(t("remote.settings", { name: "Cloudflare" })));
    fireEvent.click(screen.getByText(t("remote.forget")));
    expect(screen.getByRole("alertdialog").textContent).toContain(t("remote.forget_help"));
    expect(request).toHaveBeenCalledTimes(1);
    await act(async () => fireEvent.click(screen.getByText(t("common.confirm"))));
    expect(request.mock.calls.map(([, options]) => JSON.parse(options.body))).toEqual([
      { action: "stop", id: 2 },
      { action: "forget" },
    ]);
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
