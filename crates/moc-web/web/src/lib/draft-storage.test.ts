import { describe, expect, it } from "vitest";
import { createEmptyDocument } from "@/components/sketch/types";
import { createPaste, pasteToken } from "@/lib/pastes";
import type { Attachment, Draft } from "@/store/composer";
import {
  ASK_DRAFT_TTL_MS,
  DRAFT_SESSION_KEY,
  DRAFT_TTL_MS,
  type DraftKvBackend,
  DraftStorage,
  estimateDraftBytes,
  fitDraftToBudget,
  IndexedDbDraftBackend,
  isQuotaExceededError,
  type StoredDraftRecord,
  sanitizeDraftForStorage,
} from "./draft-storage";

class MemoryDraftBackend implements DraftKvBackend {
  readonly records = new Map<string, StoredDraftRecord>();
  hardByteLimit = Number.POSITIVE_INFINITY;
  failAllPutsWithQuota = false;
  putCount = 0;

  private currentTotalBytes(excluding: ReadonlySet<string>): number {
    let total = 0;
    for (const [key, rec] of this.records.entries()) {
      if (!excluding.has(key)) total += rec.bytes;
    }
    return total;
  }

  async getAll(): Promise<StoredDraftRecord[]> {
    return [...this.records.values()];
  }

  async get(key: string): Promise<StoredDraftRecord | undefined> {
    return this.records.get(key);
  }

  async put(record: StoredDraftRecord, deleteKeys: readonly string[] = []): Promise<void> {
    this.putCount += 1;
    if (this.failAllPutsWithQuota) {
      throw new DOMException("Storage full", "QuotaExceededError");
    }
    const removed = new Set(deleteKeys);
    removed.add(record.key);
    const nextBytes = this.currentTotalBytes(removed) + record.bytes;
    if (nextBytes > this.hardByteLimit) {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    }
    for (const key of deleteKeys) this.records.delete(key);
    this.records.set(record.key, record);
  }

  async remove(keys: readonly string[]): Promise<void> {
    for (const key of keys) this.records.delete(key);
  }
}

function makeImage(id: string, payloadBytes: number, withSketch = false): Attachment {
  const data = "A".repeat(payloadBytes);
  return {
    id,
    name: `${id}.png`,
    source: { Base64: { media_type: "image/png", data } },
    ...(withSketch
      ? {
          sketch: {
            ...createEmptyDocument(),
            elements: [
              { id: "bg", type: "image", x: 0, y: 0, width: 1000, height: 1000, fileId: "f-bg" },
            ],
            files: {
              "f-bg": {
                id: "f-bg",
                mimeType: "image/png",
                dataURL: `data:image/png;base64,${"B".repeat(payloadBytes)}`,
              },
            },
          },
        }
      : {}),
  };
}

function makeDraft(text: string, extra: Partial<Draft> = {}): Draft {
  return { text, images: [], files: [], ...extra };
}

describe("draft-storage 清洗、估算与降级", () => {
  it("清洗草稿时剔除未引用粘贴块、瞬态 uploading 标记及 Ask 未上传文件", () => {
    const used = createPaste("used", "被引用内容");
    const orphan = createPaste("orphan", "已删掉的粘贴内容");
    const blob = new File(["hello"], "notes.txt", { type: "text/plain" });

    const cleaned = sanitizeDraftForStorage("ses-1", {
      text: `看下 ${pasteToken("used")}`,
      images: [],
      files: [
        { id: "f1", name: "done.ts", size: 12, path: "/tmp/done.ts", blob, uploading: false },
        { id: "f2", name: "pending.txt", size: 5, blob, uploading: true },
        { id: "f3", name: "broken.txt", size: 1 },
      ],
      pastes: [used, orphan],
    });

    expect(cleaned).toEqual({
      text: "看下 [paste#used]",
      images: [],
      files: [
        { id: "f1", name: "done.ts", size: 12, path: "/tmp/done.ts" },
        { id: "f2", name: "pending.txt", size: 5, blob },
      ],
      pastes: [used],
    });

    // Ask 草稿剔除尚未拿到 path 的文件，防止刷新后提交按钮永久卡死。
    const askCleaned = sanitizeDraftForStorage("ask:req-1:q1", {
      text: "补充说明",
      images: [],
      files: [
        { id: "f1", name: "done.ts", size: 12, path: "/tmp/done.ts" },
        { id: "f2", name: "uploading.txt", size: 5, blob, uploading: true },
      ],
    });
    expect(askCleaned?.files).toEqual([
      { id: "f1", name: "done.ts", size: 12, path: "/tmp/done.ts" },
    ]);

    // 仅剩残留未引用 pastes 且正文为空时视为彻底空草稿。
    expect(
      sanitizeDraftForStorage("ses-1", {
        text: "",
        images: [],
        files: [],
        pastes: [orphan],
      }),
    ).toBeNull();
  });

  it("单条草稿超出预算时优先剥离未上传大文件，再剥离草图源，最后保留图片连续前缀以保 #N 序号不错位", () => {
    const bigBlob = new File([new Uint8Array(8_000)], "video.mp4");
    const draftWithFile = makeDraft("分析 #video.mp4 和 #1", {
      images: [makeImage("img1", 400)],
      files: [
        { id: "uploaded", name: "small.ts", size: 100, path: "/repo/small.ts" },
        { id: "big", name: "video.mp4", size: 8_000, blob: bigBlob },
      ],
    });

    const fitFiles = fitDraftToBudget(draftWithFile, 3_000);
    expect(fitFiles?.degraded).toBe("files");
    expect(fitFiles?.draft.text).toBe("分析 #video.mp4 和 #1");
    expect(fitFiles?.draft.images).toHaveLength(1);
    expect(fitFiles?.draft.files).toEqual([
      { id: "uploaded", name: "small.ts", size: 100, path: "/repo/small.ts" },
    ]);

    // 含矢量草图源时先去掉 sketch，保留三张图片本身及顺序。
    const draftWithSketch = makeDraft("对比 #1 #2", {
      images: [makeImage("img1", 1_000, true), makeImage("img2", 1_000, false)],
    });
    const withoutSketch = fitDraftToBudget(draftWithSketch, 4_000);
    expect(withoutSketch?.degraded).toBe("attachments");
    expect(withoutSketch?.draft.images.map((img) => img.id)).toEqual(["img1", "img2"]);
    expect(withoutSketch?.draft.images[0].sketch).toBeUndefined();

    // 继续压缩预算时只保留前缀 [0..k)，绝不删中间图导致 #N 错位。
    const prefixOnly = fitDraftToBudget(draftWithSketch, 2_200);
    expect(prefixOnly?.degraded).toBe("attachments");
    expect(prefixOnly?.draft.images.map((img) => img.id)).toEqual(["img1"]);
    expect(prefixOnly?.draft.text).toBe("对比 #1 #2");
  });
});

describe("DraftStorage 过期、滚动淘汰与配额自愈", () => {
  it("按 TTL 自动过期并清理：普通会话 7 天过期，Ask 草稿 24 小时过期", async () => {
    let now = 1_700_000_000_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, { now: () => now });

    await storage.save("ses-old", makeDraft("十天前未发完的草稿"));
    await storage.save("ask:req-1:q1", makeDraft("临时补充"));
    await storage.save(DRAFT_SESSION_KEY, makeDraft("新建草稿"));

    // 推进 25 小时：Ask 过期，普通草稿仍在有效期内。
    now += ASK_DRAFT_TTL_MS + 60_000;
    const afterOneDay = await storage.loadAll();
    expect(afterOneDay.map((item) => item.key).sort()).toEqual([DRAFT_SESSION_KEY, "ses-old"]);
    expect(backend.records.has("ask:req-1:q1")).toBe(false);

    // 推进到第 8 天：旧草稿过期，重启后不会恢复。
    now += DRAFT_TTL_MS;
    const afterEightDays = await storage.loadAll();
    expect(afterEightDays).toEqual([]);
    expect(backend.records.size).toBe(0);
  });

  it("按条数上限与总字节预算执行 LRU 滚动淘汰，编辑过的草稿顺延为最新", async () => {
    let now = 10_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, {
      now: () => now,
      maxCount: 3,
      maxTotalBytes: 4_000,
      maxSingleBytes: 3_000,
    });

    await storage.save("s1", makeDraft("草稿 1"));
    now += 100;
    await storage.save("s2", makeDraft("草稿 2"));
    now += 100;
    await storage.save("s3", makeDraft("草稿 3"));
    // 重新编辑 s1，使其成为最新，下次超限时应淘汰 s2 而非 s1。
    now += 100;
    await storage.save("s1", makeDraft("草稿 1 更新"));
    now += 100;
    await storage.save("s4", makeDraft("草稿 4"));

    expect([...backend.records.keys()].sort()).toEqual(["s1", "s3", "s4"]);

    // 写入一条较大草稿触发总字节预算淘汰，优先删最旧的 s3。
    now += 100;
    const bigDraft = makeDraft("x".repeat(1_200)); // ~2464 bytes
    await storage.save("s5", bigDraft);
    expect(backend.records.has("s5")).toBe(true);
    expect(backend.records.has("s3")).toBe(false);
    const totalBytes = [...backend.records.values()].reduce((acc, rec) => acc + rec.bytes, 0);
    expect(totalBytes).toBeLessThanOrEqual(4_000);
  });

  it("遭遇真实浏览器 QuotaExceededError 时先清过期与旧草稿腾挪空间，仍超限时降级保正文", async () => {
    let now = 100_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, {
      now: () => now,
      maxCount: 20,
      maxTotalBytes: 100_000,
      maxSingleBytes: 50_000,
    });

    // 先存三条带图的旧草稿，每条约 ~3.2 KB。
    await storage.save("old-1", makeDraft("旧1", { images: [makeImage("a", 2_000)] }));
    now += 10;
    await storage.save("old-2", makeDraft("旧2", { images: [makeImage("b", 2_000)] }));
    now += 10;
    await storage.save("old-3", makeDraft("旧3", { images: [makeImage("c", 2_000)] }));

    // 突然收紧浏览器真实磁盘配额到 5 KB：新写入 3.2 KB 必须自动腾挪旧草稿后成功。
    backend.hardByteLimit = 5_000;
    now += 10;
    const freshResult = await storage.save(
      "fresh",
      makeDraft("新草稿", { images: [makeImage("d", 2_000)] }),
    );
    expect(freshResult.status).toBe("saved");
    expect(backend.records.has("fresh")).toBe(true);
    expect(backend.records.has("old-1")).toBe(false);

    // 进一步收紧真实配额到 1.5 KB：即使清空全部旧草稿也装不下大图，应自动降级保住正文！
    backend.hardByteLimit = 1_500;
    now += 10;
    const hugeResult = await storage.save(
      "huge",
      makeDraft("极其重要的长提示词正文", { images: [makeImage("e", 3_000)] }),
    );
    expect(hugeResult.status).toBe("degraded");
    if (hugeResult.status === "degraded") expect(hugeResult.reason).toBe("attachments");
    expect(backend.records.get("huge")?.draft.text).toBe("极其重要的长提示词正文");
    expect(backend.records.get("huge")?.draft.images).toEqual([]);

    // 模拟磁盘彻底 0 字节可写：优雅返回 failed/quota，不抛异常。
    backend.failAllPutsWithQuota = true;
    const failed = await storage.save("blocked", makeDraft("无法落盘"));
    expect(failed).toEqual({ status: "failed", reason: "quota" });
  });

  it("快速先写后删不会乱序复活，且 pruneSessions 清理孤儿会话时保护新建与活跃草稿", async () => {
    let now = 500_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, { now: () => now });

    // 同时发出写与删，旧写入被版本戳跳过，最终库中为空。
    const savePromise = storage.save("ses-race", makeDraft("刚发出去的消息"));
    const removePromise = storage.remove(["ses-race"]);
    const [saveRes] = await Promise.all([savePromise, removePromise]);
    expect(saveRes.status).toBe("superseded");
    expect(backend.records.has("ses-race")).toBe(false);

    // 写入多个会话并在 2 分钟后模拟服务端会话列表刷新。
    await storage.save("live-1", makeDraft("活跃会话"));
    await storage.save("deleted-1", makeDraft("服务端已删会话"));
    await storage.save("protected-1", makeDraft("本地打开中的会话"));
    await storage.save(DRAFT_SESSION_KEY, makeDraft("欢迎页草稿"));
    await storage.save("ask:req-1:q1", makeDraft("Ask 草稿"));

    now += 120_000;
    await storage.save("just-created", makeDraft("刚创建的会话"));

    const pruned = await storage.pruneSessions(new Set(["live-1"]), new Set(["protected-1"]));
    expect(pruned).toEqual(["deleted-1"]);
    expect([...backend.records.keys()].sort()).toEqual([
      "ask:req-1:q1",
      DRAFT_SESSION_KEY,
      "just-created",
      "live-1",
      "protected-1",
    ]);
  });

  it("IndexedDbDraftBackend 正确建库、提交事务、遇到连接关闭自动重连并透传 QuotaExceededError", async () => {
    const storeData = new Map<string, StoredDraftRecord>();
    let openCalls = 0;
    let failNextTxWithClosing = false;
    let abortNextPutWithQuota = false;

    const createFakeDb = () => {
      const storeNames = new Set<string>();
      const db = {
        objectStoreNames: { contains: (name: string) => storeNames.has(name) },
        createObjectStore: (name: string) => {
          storeNames.add(name);
          return { createIndex: () => ({}) };
        },
        close: () => undefined,
        onversionchange: null as null | (() => void),
        onclose: null as null | (() => void),
        transaction: (_storeName: string, _mode: IDBTransactionMode) => {
          if (failNextTxWithClosing) {
            failNextTxWithClosing = false;
            throw new DOMException("The database connection is closing.", "InvalidStateError");
          }
          const tx = {
            error: null as DOMException | null,
            oncomplete: null as null | (() => void),
            onabort: null as null | (() => void),
            onerror: null as null | (() => void),
            abort: () => {
              queueMicrotask(() => tx.onabort?.());
            },
            objectStore: () => ({
              getAll: () => {
                const req = {
                  result: [...storeData.values()],
                  error: null,
                  onsuccess: null as null | (() => void),
                  onerror: null as null | (() => void),
                };
                queueMicrotask(() => {
                  req.onsuccess?.();
                  tx.oncomplete?.();
                });
                return req;
              },
              get: (key: string) => {
                const req = {
                  result: storeData.get(key),
                  error: null,
                  onsuccess: null as null | (() => void),
                  onerror: null as null | (() => void),
                };
                queueMicrotask(() => {
                  req.onsuccess?.();
                  tx.oncomplete?.();
                });
                return req;
              },
              put: (record: StoredDraftRecord) => {
                const req = {
                  result: record.key,
                  error: null as DOMException | null,
                  onsuccess: null as null | (() => void),
                  onerror: null as null | (() => void),
                };
                queueMicrotask(() => {
                  if (abortNextPutWithQuota) {
                    abortNextPutWithQuota = false;
                    tx.error = new DOMException("Quota exceeded", "QuotaExceededError");
                    tx.onabort?.();
                    return;
                  }
                  storeData.set(record.key, record);
                  req.onsuccess?.();
                  tx.oncomplete?.();
                });
                return req;
              },
              delete: (key: string) => {
                storeData.delete(key);
                queueMicrotask(() => tx.oncomplete?.());
                return {};
              },
            }),
          };
          return tx;
        },
      };
      return db;
    };

    const fakeFactory = {
      open: () => {
        openCalls += 1;
        const db = createFakeDb();
        const req = {
          result: db,
          error: null,
          onupgradeneeded: null as null | (() => void),
          onsuccess: null as null | (() => void),
          onerror: null as null | (() => void),
          onblocked: null as null | (() => void),
        };
        queueMicrotask(() => {
          if (openCalls === 1) req.onupgradeneeded?.();
          req.onsuccess?.();
        });
        return req;
      },
    } as unknown as IDBFactory;

    const backend = new IndexedDbDraftBackend(fakeFactory);
    const rec: StoredDraftRecord = {
      key: "s1",
      draft: makeDraft("hello idb"),
      bytes: estimateDraftBytes(makeDraft("hello idb")),
      updatedAt: 1000,
      expiresAt: 9000,
    };
    await backend.put(rec);
    expect(await backend.get("s1")).toEqual(rec);

    // 连接关闭异常自动重连重试一次。
    failNextTxWithClosing = true;
    expect(await backend.getAll()).toEqual([rec]);
    expect(openCalls).toBe(2);

    // 事务 onabort 携带 QuotaExceededError 时准确透传识别。
    abortNextPutWithQuota = true;
    await expect(backend.put(rec)).rejects.toSatisfy((err: unknown) => isQuotaExceededError(err));
  });
});
