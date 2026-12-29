import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  DRAFT_TTL_MS,
  type DraftKvBackend,
  type DraftPutLiteOptions,
  DraftStorage,
  estimateDraftBytes,
  type StoredAttachmentRecord,
  type StoredDraftLiteRecord,
  splitDraftToLiteAndAttachments,
} from "@/lib/draft-storage";
import { useAsk } from "./ask";
import { type Attachment, askDraftKey, type Draft, useComposer } from "./composer";
import {
  type ComposerPersistenceController,
  createComposerPersistence,
  type DraftWarnKind,
} from "./composer-persist";
import { browseInputHistory, clearInputHistory, recordInputHistory } from "./input-history";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";

class FakeBackend implements DraftKvBackend {
  readonly drafts = new Map<string, StoredDraftLiteRecord>();
  readonly attachments = new Map<string, StoredAttachmentRecord>();
  hardByteLimit = Number.POSITIVE_INFINITY;
  failAllPutsWithQuota = false;
  listLiteGate: Promise<void> | null = null;
  getLiteGateByKey = new Map<string, Promise<void>>();

  listLiteCount = 0;
  getAttachmentsCalls: string[] = [];
  attachmentPutCount = 0;
  attachmentDeleteCount = 0;

  seed(key: string, draft: Draft, updatedAt = 100, expiresAt = updatedAt + DRAFT_TTL_MS): void {
    const bytes = estimateDraftBytes(draft);
    const { lite, attachments } = splitDraftToLiteAndAttachments(
      key,
      draft,
      bytes,
      updatedAt,
      expiresAt,
    );
    this.drafts.set(key, lite);
    for (const att of attachments) {
      this.attachments.set(att.attachmentKey, att);
    }
  }

  private cascadeDeleteAttachments(draftKey: string): void {
    for (const [attKey, att] of this.attachments.entries()) {
      if (att.draftKey === draftKey) {
        this.attachments.delete(attKey);
        this.attachmentDeleteCount += 1;
      }
    }
  }

  async listLite(): Promise<StoredDraftLiteRecord[]> {
    this.listLiteCount += 1;
    if (this.listLiteGate) await this.listLiteGate;
    return [...this.drafts.values()];
  }

  async getLite(key: string): Promise<StoredDraftLiteRecord | undefined> {
    const gate = this.getLiteGateByKey.get(key);
    if (gate) await gate;
    return this.drafts.get(key);
  }

  async getAttachments(draftKey: string): Promise<StoredAttachmentRecord[]> {
    this.getAttachmentsCalls.push(draftKey);
    const result: StoredAttachmentRecord[] = [];
    for (const att of this.attachments.values()) {
      if (att.draftKey === draftKey) result.push(att);
    }
    return result;
  }

  async putLite(record: StoredDraftLiteRecord, options?: DraftPutLiteOptions): Promise<void> {
    if (this.failAllPutsWithQuota) {
      throw new DOMException("Full", "QuotaExceededError");
    }
    const deleteDraftKeys = options?.deleteDraftKeys ?? [];
    const removed = new Set(deleteDraftKeys);
    removed.add(record.key);
    let total = record.bytes;
    for (const [key, item] of this.drafts.entries()) {
      if (!removed.has(key)) total += item.bytes;
    }
    if (total > this.hardByteLimit) {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    }
    for (const key of deleteDraftKeys) {
      this.drafts.delete(key);
      this.cascadeDeleteAttachments(key);
    }
    for (const attKey of options?.attachments?.deleteKeys ?? []) {
      if (this.attachments.delete(attKey)) this.attachmentDeleteCount += 1;
    }
    for (const att of options?.attachments?.put ?? []) {
      this.attachments.set(att.attachmentKey, att);
      this.attachmentPutCount += 1;
    }
    this.drafts.set(record.key, record);
  }

  async remove(keys: readonly string[]): Promise<void> {
    for (const key of keys) {
      this.drafts.delete(key);
      this.cascadeDeleteAttachments(key);
    }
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

function makeBigImage(id: string, bytes = 256 * 1024): Attachment {
  return {
    id,
    name: `${id}.png`,
    source: { Base64: { media_type: "image/png", data: "A".repeat(bytes) } },
  };
}

const controllers: ComposerPersistenceController[] = [];

function trackController(controller: ComposerPersistenceController): ComposerPersistenceController {
  controllers.push(controller);
  return controller;
}

beforeEach(() => {
  vi.useFakeTimers();
  useComposer.setState({ drafts: {}, pending: {} });
  useTabs.setState({ open: [], active: null });
  useAsk.setState({ byRequest: {} });
  useTranscript.setState({ asks: {} });
});

afterEach(() => {
  while (controllers.length > 0) controllers.pop()?.dispose();
  useComposer.setState({ drafts: {}, pending: {} });
  useTabs.setState({ open: [], active: null });
  useAsk.setState({ byRequest: {} });
  useTranscript.setState({ asks: {} });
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
    expect(backend.drafts.get("ses-1")?.text).toBe("未发送");
    composer.setText("ses-1", "历史编辑后");
    expect(browseInputHistory("ses-1", "workspace", "/a", "down", 0)).toBeUndefined();
    await controller.flush();
    expect(backend.drafts.get("ses-1")?.text).toBe("历史编辑后");
    clearInputHistory();
  });

  it("刷新或重启后按活跃会话懒加载恢复草稿；清空/发送时零防抖立刻删库防止幽灵草稿", async () => {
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
    expect(backend.drafts.has("ses-1")).toBe(true);
    expect(backend.drafts.has("draft-session")).toBe(true);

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

    // 启动时仅恢复当前活跃的 draft-session，后台未打开的 ses-1 尚未拉入内存。
    expect(useComposer.getState().drafts["draft-session"]?.text).toBe("新建会话的提示词");
    expect(useComposer.getState().drafts["ses-1"]).toBeUndefined();

    // 切换到 ses-1 后按需懒加载完整恢复正文与图片附件。
    useTabs.getState().add("ses-1", true);
    await second.flush();
    expect(useComposer.getState().drafts["ses-1"]).toMatchObject({
      text: "正在写的长提示词",
      images: [{ id: "img-1", name: "shot.png" }],
    });

    // 刚刚打字排队尚未防抖结束，立刻按发送清空草稿：必须零延迟删库且不能复活。
    useComposer.getState().setText("ses-1", "即将发出的内容");
    useComposer.getState().clearDraft("ses-1");
    await second.flush();
    await vi.advanceTimersByTimeAsync(1_500);
    expect(backend.drafts.has("ses-1")).toBe(false);
    expect(backend.attachments.size).toBe(0);
  });

  it("冷启动验证：预置 20 条带多 MB 附件的草稿，启动仅加载轻量目录与当前活跃会话附件", async () => {
    const now = 1_700_000_000_000;
    const backend = new FakeBackend();

    for (let i = 0; i < 20; i += 1) {
      backend.seed(
        `ses-${i}`,
        {
          text: `草稿 ${i}`,
          images: [makeBigImage(`img-${i}`, 512 * 1024)],
          files: [],
        },
        now - i * 1000,
        now + DRAFT_TTL_MS,
      );
    }

    useTabs.setState({ open: ["ses-0"], active: "ses-0" });
    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => now }),
        now: () => now,
        attachWindowEvents: false,
      }),
    );
    await controller.ready;

    // 启动仅读取轻量目录和活跃会话 ses-0 的附件，其余 19 个未访问会话未被拉入内存或读取附件库。
    expect(backend.listLiteCount).toBe(1);
    expect(backend.getAttachmentsCalls).toEqual(["ses-0"]);
    expect(Object.keys(useComposer.getState().drafts)).toEqual(["ses-0"]);
    expect(useComposer.getState().drafts["ses-0"]?.images).toHaveLength(1);

    // 切换到 ses-7 时按需加载 ses-7 的正文与附件。
    useTabs.getState().add("ses-7", true);
    await controller.flush();
    expect(backend.getAttachmentsCalls).toEqual(["ses-0", "ses-7"]);
    expect(useComposer.getState().drafts["ses-7"]?.text).toBe("草稿 7");
    expect(useComposer.getState().drafts["ses-7"]?.images[0]?.id).toBe("img-7");
  });

  it("支持展开态 Ask 草稿按需懒加载，收起态 Ask 不主动加载直至展开", async () => {
    const now = 1_700_000_000_000;
    const backend = new FakeBackend();
    const askKey = askDraftKey("req-42", "q1");

    backend.seed("ses-1", { text: "主草稿", images: [], files: [] }, now);
    backend.seed(
      askKey,
      { text: "Ask 补充说明", images: [makeBigImage("ask-img", 4_096)], files: [] },
      now,
    );

    useTabs.setState({ open: ["ses-1"], active: "ses-1" });
    useAsk.setState({
      byRequest: {
        "req-42": { index: 0, selected: {}, highlight: {}, parked: true, submitting: false },
      },
    });
    useTranscript.setState({
      asks: {
        "ses-1": [
          {
            request_id: "req-42",
            prompt_id: "prompt-1",
            session_id: "ses-1",
            questions: [{ id: "q1", header: "Q1", question: "说明", options: [], multi: false }],
          },
        ],
      },
    });

    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => now }),
        now: () => now,
        attachWindowEvents: false,
      }),
    );
    await controller.ready;

    // Ask 处于收起态（parked: true），启动不加载 Ask 附件。
    expect(useComposer.getState().drafts["ses-1"]?.text).toBe("主草稿");
    expect(useComposer.getState().drafts[askKey]).toBeUndefined();
    expect(backend.getAttachmentsCalls).toEqual([]);

    // 展开 Ask 后立即按需恢复 Ask 草稿与附件。
    useAsk.getState().setParked("req-42", false);
    await controller.flush();
    expect(backend.getAttachmentsCalls).toEqual([askKey]);
    expect(useComposer.getState().drafts[askKey]?.text).toBe("Ask 补充说明");
    expect(useComposer.getState().drafts[askKey]?.images[0]?.id).toBe("ask-img");
  });

  it("纯文本零写放大：含多 MB 图片与本地文件的草稿连续 10 次文本更新，附件库写入次数为 0", async () => {
    let now = 10_000;
    const backend = new FakeBackend();
    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => now }),
        now: () => now,
        textDebounceMs: 300,
        textMaxWaitMs: 1_000,
        attachWindowEvents: false,
      }),
    );
    await controller.ready;

    const bigImg = makeBigImage("shot-1", 512 * 1024);
    const localFile = new File([new Uint8Array(256 * 1024)], "archive.zip");
    useComposer.getState().addImage("ses-edit", bigImg);
    useComposer.getState().addFile("ses-edit", {
      id: "file-1",
      name: "archive.zip",
      size: 256 * 1024,
      blob: localFile,
    });
    await vi.advanceTimersByTimeAsync(100);
    await controller.flush();
    expect(backend.attachmentPutCount).toBe(2);

    // 连续 10 次文本更新并等待每次防抖落盘：draft_attachments 写入次数必须为 0。
    backend.attachmentPutCount = 0;
    backend.attachmentDeleteCount = 0;
    for (let i = 1; i <= 10; i += 1) {
      useComposer.getState().setText("ses-edit", `正在编辑第 ${i} 版提示词`);
      now += 350;
      await vi.advanceTimersByTimeAsync(350);
      await controller.flush();
    }

    expect(backend.attachmentPutCount).toBe(0);
    expect(backend.attachmentDeleteCount).toBe(0);
    expect(backend.drafts.get("ses-edit")?.text).toBe("正在编辑第 10 版提示词");
    expect(backend.drafts.get("ses-edit")?.bytes).toBeGreaterThan(512 * 1024);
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
      useComposer.getState().setText("ses-typing", "字".repeat(step));
      now += 200;
      await vi.advanceTimersByTimeAsync(200);
    }
    await Promise.resolve();
    expect(backend.drafts.get("ses-typing")?.text).toBe("字字字字字");

    // 继续打字后立即触发 pagehide（页面刷新/关闭），应立即写入而无需等防抖。
    useComposer.getState().setText("ses-typing", "最后补的一句");
    window.dispatchEvent(new Event("pagehide"));
    await controller.flush();
    expect(backend.drafts.get("ses-typing")?.text).toBe("最后补的一句");
  });

  it("异步懒加载期间用户抢先输入或清空时，晚到的磁盘恢复结果不会覆盖本地最新状态", async () => {
    const backend = new FakeBackend();
    const gateA = Promise.withResolvers<void>();
    const gateB = Promise.withResolvers<void>();
    backend.getLiteGateByKey.set("ses-a", gateA.promise);
    backend.getLiteGateByKey.set("ses-b", gateB.promise);
    backend.seed("ses-a", { text: "旧磁盘草稿 A", images: [], files: [] }, 100);
    backend.seed("ses-b", { text: "旧磁盘草稿 B", images: [], files: [] }, 100);
    backend.seed("ses-c", { text: "旧磁盘草稿 C", images: [], files: [] }, 100);

    useTabs.setState({ open: ["ses-a"], active: "ses-a" });
    const controller = trackController(
      createComposerPersistence({
        storage: new DraftStorage(backend, { now: () => 200 }),
        now: () => 200,
        attachWindowEvents: false,
      }),
    );

    // 等待目录加载完成、ses-a 进入阻塞的 loadOne。
    await Promise.resolve();
    await Promise.resolve();

    // 用户抢先在 ses-a 打了新字。
    useComposer.getState().setText("ses-a", "用户刚刚输入的新内容");
    gateA.resolve();
    await controller.ready;
    expect(useComposer.getState().drafts["ses-a"]?.text).toBe("用户刚刚输入的新内容");

    // 切换到 ses-b（loadOne 阻塞中），用户立即清空 ses-b，晚到的磁盘记录不得复活。
    useTabs.getState().add("ses-b", true);
    await Promise.resolve();
    useComposer.getState().clearDraft("ses-b");
    gateB.resolve();
    await controller.flush();
    expect(useComposer.getState().drafts["ses-b"]?.text ?? "").toBe("");
    expect(backend.drafts.has("ses-b")).toBe(false);

    // 正常切换到无抢先操作的 ses-c，完整恢复。
    useTabs.getState().add("ses-c", true);
    await controller.flush();
    expect(useComposer.getState().drafts["ses-c"]?.text).toBe("旧磁盘草稿 C");
  });

  it("长驻页面过期清扫会清掉非活跃旧草稿但保留活跃会话；跨标签页更新不拉取未打开会话到堆内存", async () => {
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

    // 另一标签页写入了一个本页从未打开的会话 ses-remote：不应拉入本页堆内存或读取其附件。
    backend.seed(
      "ses-remote",
      { text: "远端新草稿", images: [makeBigImage("remote-img", 4_096)], files: [] },
      now + 10,
    );
    backend.getAttachmentsCalls = [];
    const peerChannel = hub.connect();
    peerChannel.postMessage({
      type: "updated",
      key: "ses-remote",
      updatedAt: now + 10,
      senderId: "other-tab",
    });
    await controller.flush();
    expect(useComposer.getState().drafts["ses-remote"]).toBeUndefined();
    expect(backend.getAttachmentsCalls).toEqual([]);

    // 当本页切入 ses-remote 时，才按需加载远端更新的草稿。
    await controller.hydrateKey("ses-remote");
    expect(useComposer.getState().drafts["ses-remote"]?.text).toBe("远端新草稿");

    // 另一标签页发消息更新已加载的非活跃会话 ses-idle：应刷新内存态。
    backend.seed("ses-idle", { text: "远端修改后的闲置草稿", images: [], files: [] }, now + 20);
    peerChannel.postMessage({
      type: "updated",
      key: "ses-idle",
      updatedAt: now + 20,
      senderId: "other-tab",
    });
    await controller.flush();
    expect(useComposer.getState().drafts["ses-idle"]?.text).toBe("远端修改后的闲置草稿");

    // 另一标签页发消息清空了 ses-active：本页无未落盘编辑时应立即同步清除。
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
    expect(backend.drafts.has("ses-idle")).toBe(false);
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
