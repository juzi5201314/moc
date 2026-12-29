import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  DRAFT_TTL_MS,
  type DraftKvBackend,
  DraftStorage,
  type StoredDraftRecord,
} from "@/lib/draft-storage";
import { useComposer } from "./composer";
import {
  type ComposerPersistenceController,
  createComposerPersistence,
  type DraftWarnKind,
} from "./composer-persist";
import { browseInputHistory, clearInputHistory, recordInputHistory } from "./input-history";

class FakeBackend implements DraftKvBackend {
  readonly records = new Map<string, StoredDraftRecord>();
  hardByteLimit = Number.POSITIVE_INFINITY;
  failAllPutsWithQuota = false;
  loadAllGate: Promise<void> | null = null;

  async getAll(): Promise<StoredDraftRecord[]> {
    if (this.loadAllGate) await this.loadAllGate;
    return [...this.records.values()];
  }

  async get(key: string): Promise<StoredDraftRecord | undefined> {
    return this.records.get(key);
  }

  async put(record: StoredDraftRecord, deleteKeys: readonly string[] = []): Promise<void> {
    if (this.failAllPutsWithQuota) {
      throw new DOMException("Full", "QuotaExceededError");
    }
    const removed = new Set(deleteKeys);
    removed.add(record.key);
    let total = record.bytes;
    for (const [key, item] of this.records.entries()) {
      if (!removed.has(key)) total += item.bytes;
    }
    if (total > this.hardByteLimit) {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    }
    for (const key of deleteKeys) this.records.delete(key);
    this.records.set(record.key, record);
  }

  async remove(keys: readonly string[]): Promise<void> {
    for (const key of keys) this.records.delete(key);
  }
}

class FakeChannelHub {
  private readonly peers = new Set<FakeChannel>();
  connect(): FakeChannel {
    const peer = new FakeChannel(this);
    this.peers.add(peer);
    return peer;
  }
  broadcast(sender: FakeChannel, message: unknown): void {
    for (const peer of this.peers) {
      if (peer === sender) continue;
      peer.deliver(message);
    }
  }
  disconnect(peer: FakeChannel): void {
    this.peers.delete(peer);
  }
}

class FakeChannel {
  private readonly listeners = new Set<(event: MessageEvent) => void>();
  private readonly hub: FakeChannelHub;
  constructor(hub: FakeChannelHub) {
    this.hub = hub;
  }
  postMessage(message: unknown): void {
    this.hub.broadcast(this, message);
  }
  addEventListener(_type: "message", listener: (event: MessageEvent) => void): void {
    this.listeners.add(listener);
  }
  removeEventListener(_type: "message", listener: (event: MessageEvent) => void): void {
    this.listeners.delete(listener);
  }
  deliver(data: unknown): void {
    const event = { data } as MessageEvent;
    for (const listener of this.listeners) listener(event);
  }
  close(): void {
    this.listeners.clear();
    this.hub.disconnect(this);
  }
}

const controllers: ComposerPersistenceController[] = [];

function trackController(controller: ComposerPersistenceController): ComposerPersistenceController {
  controllers.push(controller);
  return controller;
}

beforeEach(() => {
  vi.useFakeTimers();
  useComposer.setState({ drafts: {}, pending: {} });
});

afterEach(() => {
  while (controllers.length > 0) controllers.pop()?.dispose();
  useComposer.setState({ drafts: {}, pending: {} });
  vi.useRealTimers();
});

describe("composer-persist 与 useComposer 集成", () => {
  it("翻阅不覆盖原草稿，真正编辑历史文本后才替换持久化内容", async () => {
    const backend = new FakeBackend();
    const controller = trackController(
      createComposerPersistence({ storage: new DraftStorage(backend), attachWindowEvents: false }),
    );
    await controller.ready;
    const composer = useComposer.getState();
    composer.setText("ses-1", "未发送");
    recordInputHistory("workspace", "/a", "历史");
    browseInputHistory("ses-1", "workspace", "/a", "up", 2);
    await controller.flush();
    expect(backend.records.get("ses-1")?.draft.text).toBe("未发送");
    composer.setText("ses-1", "历史编辑后");
    expect(browseInputHistory("ses-1", "workspace", "/a", "down", 0)).toBeUndefined();
    await controller.flush();
    expect(backend.records.get("ses-1")?.draft.text).toBe("历史编辑后");
    clearInputHistory();
  });
  it("刷新或重启后从 IndexedDB 恢复草稿；清空/发送时零防抖立刻删库防止幽灵草稿", async () => {
    const now = 1_700_000_000_000;
    const backend = new FakeBackend();

    const first = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => now }),
        now: () => now,
        attachWindowEvents: false,
      }),
    );
    await first.ready;

    useComposer.getState().setText("ses-1", "正在写的长提示词");
    useComposer.getState().addImage("ses-1", {
      id: "img-1",
      name: "shot.png",
      source: { Base64: { media_type: "image/png", data: "AAAA" } },
    });
    useComposer.getState().setText("draft-session", "新建会话的提示词");

    await vi.advanceTimersByTimeAsync(350);
    await first.flush();
    expect(backend.records.has("ses-1")).toBe(true);
    expect(backend.records.has("draft-session")).toBe(true);

    // 模拟刷新 / 浏览器重启：销毁旧实例并清空内存 store，再重新拉起持久化控制器。
    first.dispose();
    useComposer.setState({ drafts: {}, pending: {} });

    const second = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => now + 60_000 }),
        now: () => now + 60_000,
        attachWindowEvents: false,
      }),
    );
    await second.ready;

    expect(useComposer.getState().drafts["ses-1"]).toMatchObject({
      text: "正在写的长提示词",
      images: [{ id: "img-1", name: "shot.png" }],
    });
    expect(useComposer.getState().drafts["draft-session"]?.text).toBe("新建会话的提示词");

    // 刚刚打字排队尚未防抖结束，立刻按发送清空草稿：必须零延迟删库且不能复活。
    useComposer.getState().setText("ses-1", "即将发出的内容");
    useComposer.getState().clearDraft("ses-1");
    await second.flush();
    await vi.advanceTimersByTimeAsync(1_500);
    expect(backend.records.has("ses-1")).toBe(false);
  });

  it("连续不停打字在 maxWait 内强制落盘，pagehide 时立刻刷盘", async () => {
    let now = 1_000;
    const backend = new FakeBackend();
    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => now }),
        now: () => now,
        textDebounceMs: 300,
        textMaxWaitMs: 1_000,
        attachWindowEvents: true,
      }),
    );
    await controller.ready;

    // 每 200ms 持续按键，不触发 300ms 静止防抖，但到 1000ms maxWait 必须写入一次。
    for (let step = 1; step <= 5; step += 1) {
      useComposer.getState().setText("ses-typing", `字`.repeat(step));
      now += 200;
      await vi.advanceTimersByTimeAsync(200);
    }
    await Promise.resolve();
    expect(backend.records.get("ses-typing")?.draft.text).toBe("字字字字字");

    // 继续打字后立即触发 pagehide（页面刷新/关闭），应立即写入而无需等防抖。
    useComposer.getState().setText("ses-typing", "最后补的一句");
    window.dispatchEvent(new Event("pagehide"));
    await controller.flush();
    expect(backend.records.get("ses-typing")?.draft.text).toBe("最后补的一句");
  });

  it("启动 hydration 期间用户抢先编辑或清空时，晚到的历史记录不会覆盖本地新内容", async () => {
    const backend = new FakeBackend();
    const gate = Promise.withResolvers<void>();
    backend.loadAllGate = gate.promise;
    backend.records.set("ses-a", {
      key: "ses-a",
      draft: { text: "旧磁盘草稿 A", images: [], files: [] },
      bytes: 128,
      updatedAt: 100,
      expiresAt: 100 + DRAFT_TTL_MS,
    });
    backend.records.set("ses-b", {
      key: "ses-b",
      draft: { text: "旧磁盘草稿 B", images: [], files: [] },
      bytes: 128,
      updatedAt: 100,
      expiresAt: 100 + DRAFT_TTL_MS,
    });

    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => 200 }),
        now: () => 200,
        attachWindowEvents: false,
      }),
    );

    // 磁盘还没读完，用户已抢先在 ses-a 打了新字。
    useComposer.getState().setText("ses-a", "用户刚刚输入的新内容");
    gate.resolve();
    await controller.ready;

    expect(useComposer.getState().drafts["ses-a"]?.text).toBe("用户刚刚输入的新内容");
    expect(useComposer.getState().drafts["ses-b"]?.text).toBe("旧磁盘草稿 B");
  });

  it("长驻页面过期清扫会清掉非活跃旧草稿，但保留当前活跃会话；跨标签页删除立即同步", async () => {
    let now = 10_000;
    const backend = new FakeBackend();
    const hub = new FakeChannelHub();
    let activeKey = "ses-active";

    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => now }),
        channel: hub.connect(),
        now: () => now,
        getActiveKey: () => activeKey,
        attachWindowEvents: false,
      }),
    );
    await controller.ready;

    useComposer.getState().setText("ses-active", "当前正在看的草稿");
    useComposer.getState().setText("ses-idle", "后台闲置旧草稿");
    await vi.advanceTimersByTimeAsync(400);
    await controller.flush();

    // 另一标签页发消息清空了 ses-active：本页无未保存编辑时应立即同步清除。
    const peerChannel = hub.connect();
    peerChannel.postMessage({ type: "deleted", keys: ["ses-active"], senderId: "other-tab" });
    expect(useComposer.getState().drafts["ses-active"]).toBeUndefined();
    peerChannel.close();

    // 重新写回活跃草稿，8 天后触发过期清扫：非活跃 ses-idle 从内存和磁盘双清，活跃会话不被打断。
    useComposer.getState().setText("ses-active", "重新输入");
    await vi.advanceTimersByTimeAsync(400);
    await controller.flush();

    now += DRAFT_TTL_MS + 1_000;
    activeKey = "ses-active";
    await controller.sweepExpired();
    expect(useComposer.getState().drafts["ses-idle"]).toBeUndefined();
    expect(useComposer.getState().drafts["ses-active"]?.text).toBe("重新输入");
    expect(backend.records.has("ses-idle")).toBe(false);
  });

  it("空间紧张降级或配额彻底满时按会话去重提醒一次，不循环刷屏报错，恢复后复位提醒", async () => {
    const backend = new FakeBackend();
    backend.failAllPutsWithQuota = true;
    const warnings: DraftWarnKind[] = [];

    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => 10_000 }),
        now: () => 10_000,
        onWarn: (kind) => warnings.push(kind),
        attachWindowEvents: false,
      }),
    );
    await controller.ready;

    // 连续 3 次输入都触发满容失败，但只提醒一次。
    useComposer.getState().setText("ses-q", "第一句");
    await vi.advanceTimersByTimeAsync(350);
    await controller.flush();

    useComposer.getState().setText("ses-q", "第一句第二句");
    await vi.advanceTimersByTimeAsync(350);
    await controller.flush();

    useComposer.getState().setText("ses-q", "第一句第二句第三句");
    await vi.advanceTimersByTimeAsync(350);
    await controller.flush();

    expect(warnings).toEqual(["quota"]);

    // 空间恢复后保存成功，自动重置去重标记；下次再满容仍可正常提醒。
    backend.failAllPutsWithQuota = false;
    useComposer.getState().setText("ses-q", "恢复正常");
    await vi.advanceTimersByTimeAsync(350);
    await controller.flush();

    backend.failAllPutsWithQuota = true;
    useComposer.getState().setText("ses-q", "再次满容");
    await vi.advanceTimersByTimeAsync(350);
    await controller.flush();

    expect(warnings).toEqual(["quota", "quota"]);
  });
});
