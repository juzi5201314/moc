import { describe, expect, it } from "vitest";
import { createEmptyDocument } from "@/components/sketch/types";
import { createPaste, pasteToken } from "@/lib/pastes";
import type { Attachment, Draft } from "@/store/composer";
import {
  ASK_DRAFT_TTL_MS,
  ATTACHMENTS_STORE_NAME,
  DB_VERSION,
  DRAFT_KEY_INDEX,
  DRAFT_SESSION_KEY,
  DRAFT_TTL_MS,
  DRAFTS_STORE_NAME,
  type DraftKvBackend,
  type DraftPutLiteOptions,
  DraftStorage,
  estimateDraftBytes,
  fitDraftToBudget,
  IndexedDbDraftBackend,
  isQuotaExceededError,
  REQUESTS_STORE_NAME,
  type StoredAttachmentRecord,
  type StoredDraftLiteRecord,
  type StoredDraftRecord,
  sanitizeDraftForStorage,
} from "./draft-storage";

function estimateLiteRecordBytes(record: StoredDraftLiteRecord): number {
  let bytes = 64 + record.text.length * 2;
  if (record.pastes) {
    for (const p of record.pastes) bytes += 128 + p.content.length * 2 + p.preview.length * 2;
  }
  bytes += record.images.length * 160 + record.files.length * 160;
  return bytes;
}

class MemoryDraftBackend implements DraftKvBackend {
  readonly drafts = new Map<string, StoredDraftLiteRecord>();
  readonly attachments = new Map<string, StoredAttachmentRecord>();
  hardByteLimit = Number.POSITIVE_INFINITY;
  failAllPutsWithQuota = false;

  listLiteCount = 0;
  getLiteCount = 0;
  getAttachmentsCalls: string[] = [];
  putLiteCount = 0;
  attachmentPutCount = 0;
  attachmentDeleteCount = 0;
  lastListLiteBytes = 0;
  lastPutLiteBytes = 0;

  private currentTotalBytes(excludingDrafts: ReadonlySet<string>): number {
    let total = 0;
    for (const [key, rec] of this.drafts.entries()) {
      if (!excludingDrafts.has(key)) total += rec.bytes;
    }
    return total;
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
    const values = [...this.drafts.values()];
    this.lastListLiteBytes = values.reduce((acc, item) => acc + estimateLiteRecordBytes(item), 0);
    return values;
  }

  async getLite(key: string): Promise<StoredDraftLiteRecord | undefined> {
    this.getLiteCount += 1;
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
    this.putLiteCount += 1;
    this.lastPutLiteBytes = estimateLiteRecordBytes(record);
    if (this.failAllPutsWithQuota) {
      throw new DOMException("Storage full", "QuotaExceededError");
    }
    const deleteDraftKeys = options?.deleteDraftKeys ?? [];
    const removed = new Set(deleteDraftKeys);
    removed.add(record.key);
    const nextBytes = this.currentTotalBytes(removed) + record.bytes;
    if (nextBytes > this.hardByteLimit) {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    }
    for (const key of deleteDraftKeys) {
      this.drafts.delete(key);
      this.cascadeDeleteAttachments(key);
    }
    for (const attKey of options?.attachments?.deleteKeys ?? []) {
      if (this.attachments.delete(attKey)) {
        this.attachmentDeleteCount += 1;
      }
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

  /** 检查是否存在无对应草稿记录的孤儿附件。 */
  orphanAttachments(): StoredAttachmentRecord[] {
    const orphans: StoredAttachmentRecord[] = [];
    for (const att of this.attachments.values()) {
      if (!this.drafts.has(att.draftKey)) orphans.push(att);
    }
    return orphans;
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

/** 构造支持双对象库、索引查询与 v1->v2 游标升级的轻量 Fake IndexedDB。 */
function createFakeIndexedDb(initial?: {
  version?: number;
  drafts?: Map<string, unknown>;
  attachments?: Map<string, StoredAttachmentRecord>;
}) {
  const draftsData = initial?.drafts ?? new Map<string, unknown>();
  const attachmentsData = initial?.attachments ?? new Map<string, StoredAttachmentRecord>();
  const requestsData = new Map<string, unknown>();
  let dbVersion = initial?.version ?? 0;
  let openCalls = 0;
  let failNextTxWithClosing = false;
  let abortNextPutWithQuota = false;
  const txScopes: string[][] = [];

  const createFakeDb = () => {
    const storeNames = new Set<string>();
    if (dbVersion >= 1) storeNames.add(DRAFTS_STORE_NAME);
    if (dbVersion >= 2) storeNames.add(REQUESTS_STORE_NAME);
    if (dbVersion >= 3) storeNames.add(ATTACHMENTS_STORE_NAME);

    const makeObjectStore = (
      storeName: string,
      tx: {
        error: DOMException | null;
        oncomplete: null | (() => void);
        onabort: null | (() => void);
        onerror: null | (() => void);
      },
      autoComplete: boolean,
    ) => {
      if (storeName === DRAFTS_STORE_NAME) {
        return {
          getAll: () => {
            const req = {
              result: [...draftsData.values()],
              error: null,
              onsuccess: null as null | (() => void),
              onerror: null as null | (() => void),
            };
            queueMicrotask(() => {
              req.onsuccess?.();
              if (autoComplete) tx.oncomplete?.();
            });
            return req;
          },
          get: (key: string) => {
            const req = {
              result: draftsData.get(key),
              error: null,
              onsuccess: null as null | (() => void),
              onerror: null as null | (() => void),
            };
            queueMicrotask(() => {
              req.onsuccess?.();
              if (autoComplete) tx.oncomplete?.();
            });
            return req;
          },
          put: (record: { key: string }) => {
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
              draftsData.set(record.key, record);
              req.onsuccess?.();
              if (autoComplete) tx.oncomplete?.();
            });
            return req;
          },
          delete: (key: string) => {
            draftsData.delete(key);
            return {};
          },
          openCursor: () => {
            const entries = [...draftsData.entries()];
            let idx = 0;
            const req = {
              result: null as unknown,
              onsuccess: null as null | (() => void),
              onerror: null as null | (() => void),
            };
            const emitNext = () => {
              queueMicrotask(() => {
                if (idx >= entries.length) {
                  req.result = null;
                  req.onsuccess?.();
                  return;
                }
                const [key, value] = entries[idx];
                idx += 1;
                req.result = {
                  key,
                  value,
                  update: (nextValue: unknown) => {
                    draftsData.set(key, nextValue);
                  },
                  delete: () => {
                    draftsData.delete(key);
                  },
                  continue: () => {
                    emitNext();
                  },
                };
                req.onsuccess?.();
              });
            };
            emitNext();
            return req;
          },
        };
      }

      if (storeName === REQUESTS_STORE_NAME) {
        return {
          get: (key: string) => {
            const req = {
              result: requestsData.get(key),
              error: null,
              onsuccess: null as null | (() => void),
              onerror: null as null | (() => void),
            };
            queueMicrotask(() => {
              req.onsuccess?.();
            });
            return req;
          },
          getKey: (key: string) => {
            const req = {
              result: requestsData.has(key) ? key : undefined,
              error: null,
              onsuccess: null as null | (() => void),
              onerror: null as null | (() => void),
            };
            queueMicrotask(() => {
              req.onsuccess?.();
            });
            return req;
          },
          add: (record: { requestId: string }) => {
            requestsData.set(record.requestId, record);
            return {};
          },
          put: (record: { requestId: string }) => {
            requestsData.set(record.requestId, record);
            return {};
          },
          delete: (key: string) => {
            requestsData.delete(key);
            return {};
          },
        };
      }

      // draft_attachments store
      return {
        put: (record: StoredAttachmentRecord) => {
          attachmentsData.set(record.attachmentKey, record);
          return {};
        },
        delete: (key: string) => {
          attachmentsData.delete(key);
          return {};
        },
        index: (indexName: string) => {
          if (indexName !== DRAFT_KEY_INDEX) throw new Error(`Unknown index: ${indexName}`);
          return {
            getAll: (draftKey: string) => {
              const req = {
                result: [...attachmentsData.values()].filter((item) => item.draftKey === draftKey),
                error: null,
                onsuccess: null as null | (() => void),
                onerror: null as null | (() => void),
              };
              queueMicrotask(() => {
                req.onsuccess?.();
                if (autoComplete) tx.oncomplete?.();
              });
              return req;
            },
            getAllKeys: (draftKey: string) => {
              const req = {
                result: [...attachmentsData.values()]
                  .filter((item) => item.draftKey === draftKey)
                  .map((item) => item.attachmentKey),
                error: null,
                onsuccess: null as null | (() => void),
                onerror: null as null | (() => void),
              };
              queueMicrotask(() => {
                req.onsuccess?.();
              });
              return req;
            },
          };
        },
      };
    };

    const db = {
      objectStoreNames: { contains: (name: string) => storeNames.has(name) },
      createObjectStore: (name: string) => {
        storeNames.add(name);
        return { createIndex: () => ({}) };
      },
      close: () => undefined,
      onversionchange: null as null | (() => void),
      onclose: null as null | (() => void),
      transaction: (scope: string | string[], mode: IDBTransactionMode) => {
        if (failNextTxWithClosing) {
          failNextTxWithClosing = false;
          throw new DOMException("The database connection is closing.", "InvalidStateError");
        }
        const names = Array.isArray(scope) ? scope : [scope];
        txScopes.push(names);
        const tx = {
          error: null as DOMException | null,
          oncomplete: null as null | (() => void),
          onabort: null as null | (() => void),
          onerror: null as null | (() => void),
          abort: () => {
            queueMicrotask(() => tx.onabort?.());
          },
          objectStore: (name: string) => makeObjectStore(name, tx, true),
        };
        // 对于纯删除事务（不调用 drafts.put），在微任务链末尾自动触发 oncomplete。
        if (mode === "readwrite" && names.includes(ATTACHMENTS_STORE_NAME)) {
          queueMicrotask(() => {
            queueMicrotask(() => {
              if (!tx.error) tx.oncomplete?.();
            });
          });
        }
        return tx;
      },
    };
    return { db, makeObjectStore };
  };

  const factory = {
    open: (_name: string, targetVersion: number) => {
      openCalls += 1;
      const { db, makeObjectStore } = createFakeDb();
      const upgradeTx = {
        error: null as DOMException | null,
        oncomplete: null as null | (() => void),
        onabort: null as null | (() => void),
        onerror: null as null | (() => void),
        objectStore: (name: string) => makeObjectStore(name, upgradeTx, false),
      };
      const req = {
        result: db,
        error: null,
        transaction: upgradeTx,
        onupgradeneeded: null as null | ((event: { oldVersion: number }) => void),
        onsuccess: null as null | (() => void),
        onerror: null as null | (() => void),
        onblocked: null as null | (() => void),
      };
      queueMicrotask(() => {
        if (dbVersion < targetVersion) {
          const prevVersion = dbVersion;
          dbVersion = targetVersion;
          req.onupgradeneeded?.({ oldVersion: prevVersion });
          // 等待升级游标微任务链跑完再触发 onsuccess。
          setTimeout(() => req.onsuccess?.(), 0);
        } else {
          req.onsuccess?.();
        }
      });
      return req;
    },
  } as unknown as IDBFactory;

  return {
    factory,
    draftsData,
    attachmentsData,
    txScopes,
    getOpenCalls: () => openCalls,
    setFailNextTxWithClosing: (v: boolean) => {
      failNextTxWithClosing = v;
    },
    setAbortNextPutWithQuota: (v: boolean) => {
      abortNextPutWithQuota = v;
    },
  };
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

    // 含矢量草图源时先去掉 sketch，保留图片本身及顺序。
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

describe("DraftStorage 过期、滚动淘汰、级联清理与配额自愈", () => {
  it("按 TTL 自动过期并级联清理附件：普通会话 7 天过期，Ask 草稿 24 小时过期", async () => {
    let now = 1_700_000_000_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, { now: () => now });

    await storage.save(
      "ses-old",
      makeDraft("十天前未发完的草稿", { images: [makeImage("i1", 500)] }),
    );
    await storage.save("ask:req-1:q1", makeDraft("临时补充", { images: [makeImage("i2", 500)] }));
    await storage.save(DRAFT_SESSION_KEY, makeDraft("新建草稿"));

    // 推进 25 小时：Ask 过期，普通草稿仍在有效期内，且 Ask 附件被级联删除无孤儿。
    now += ASK_DRAFT_TTL_MS + 60_000;
    const afterOneDay = await storage.loadAll();
    expect(afterOneDay.map((item) => item.key).sort()).toEqual([DRAFT_SESSION_KEY, "ses-old"]);
    expect(backend.drafts.has("ask:req-1:q1")).toBe(false);
    expect(backend.orphanAttachments()).toEqual([]);

    // 推进到第 8 天：旧草稿过期，重启后不会恢复且附件库彻底清空。
    now += DRAFT_TTL_MS;
    const afterEightDays = await storage.loadAll();
    expect(afterEightDays).toEqual([]);
    expect(backend.drafts.size).toBe(0);
    expect(backend.attachments.size).toBe(0);
  });

  it("按条数上限与总字节预算执行 LRU 滚动淘汰并级联清理附件，编辑过的草稿顺延为最新", async () => {
    let now = 10_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, {
      now: () => now,
      maxCount: 3,
      maxTotalBytes: 4_000,
      maxSingleBytes: 3_000,
    });

    await storage.save("s1", makeDraft("草稿 1", { images: [makeImage("a1", 200)] }));
    now += 100;
    await storage.save("s2", makeDraft("草稿 2", { images: [makeImage("a2", 200)] }));
    now += 100;
    await storage.save("s3", makeDraft("草稿 3", { images: [makeImage("a3", 200)] }));
    // 重新编辑 s1，使其成为最新，下次超限时应淘汰 s2 而非 s1。
    now += 100;
    await storage.save("s1", makeDraft("草稿 1 更新", { images: [makeImage("a1", 200)] }));
    now += 100;
    await storage.save("s4", makeDraft("草稿 4"));

    expect([...backend.drafts.keys()].sort()).toEqual(["s1", "s3", "s4"]);
    expect(backend.orphanAttachments()).toEqual([]);

    // 写入一条较大草稿触发总字节预算淘汰，优先删最旧的 s3 并级联清理 s3 的附件。
    now += 100;
    const bigDraft = makeDraft("x".repeat(1_200)); // ~2464 bytes
    await storage.save("s5", bigDraft);
    expect(backend.drafts.has("s5")).toBe(true);
    expect(backend.drafts.has("s3")).toBe(false);
    expect(backend.orphanAttachments()).toEqual([]);
    const totalBytes = [...backend.drafts.values()].reduce((acc, rec) => acc + rec.bytes, 0);
    expect(totalBytes).toBeLessThanOrEqual(4_000);
  });

  it("遭遇真实浏览器 QuotaExceededError 时仅扫描轻量库腾挪空间，级联清理孤儿附件并降级保正文", async () => {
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

    // 突然收紧浏览器真实磁盘配额到 5 KB：新写入 3.2 KB 必须自动腾挪旧草稿后成功，且全程不读附件库。
    backend.getAttachmentsCalls = [];
    backend.hardByteLimit = 5_000;
    now += 10;
    const freshResult = await storage.save(
      "fresh",
      makeDraft("新草稿", { images: [makeImage("d", 2_000)] }),
    );
    expect(freshResult.status).toBe("saved");
    expect(backend.drafts.has("fresh")).toBe(true);
    expect(backend.drafts.has("old-1")).toBe(false);
    expect(backend.getAttachmentsCalls).toEqual([]);
    expect(backend.orphanAttachments()).toEqual([]);

    // 进一步收紧真实配额到 1.5 KB：即使清空全部旧草稿也装不下大图，应自动降级保住正文且无孤儿附件！
    backend.hardByteLimit = 1_500;
    now += 10;
    const hugeResult = await storage.save(
      "huge",
      makeDraft("极其重要的长提示词正文", { images: [makeImage("e", 3_000)] }),
    );
    expect(hugeResult.status).toBe("degraded");
    if (hugeResult.status === "degraded") expect(hugeResult.reason).toBe("attachments");
    expect(backend.drafts.get("huge")?.text).toBe("极其重要的长提示词正文");
    expect(backend.drafts.get("huge")?.images).toEqual([]);
    expect(backend.attachments.size).toBe(0);

    // 模拟磁盘彻底 0 字节可写：优雅返回 failed/quota，不抛异常。
    backend.failAllPutsWithQuota = true;
    const failed = await storage.save("blocked", makeDraft("无法落盘"));
    expect(failed).toEqual({ status: "failed", reason: "quota" });
  });

  it("快速先写后删不会乱序复活，且 pruneSessions 清理孤儿会话时级联删除附件并保护新建与活跃草稿", async () => {
    let now = 500_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, { now: () => now });

    // 同时发出写与删，旧写入被版本戳跳过，最终库中为空。
    const savePromise = storage.save("ses-race", makeDraft("刚发出去的消息"));
    const removePromise = storage.remove(["ses-race"]);
    const [saveRes] = await Promise.all([savePromise, removePromise]);
    expect(saveRes.status).toBe("superseded");
    expect(backend.drafts.has("ses-race")).toBe(false);

    // 写入多个会话并在 2 分钟后模拟服务端会话列表刷新。
    await storage.save("live-1", makeDraft("活跃会话", { images: [makeImage("l1", 300)] }));
    await storage.save(
      "deleted-1",
      makeDraft("服务端已删会话", { images: [makeImage("d1", 300)] }),
    );
    await storage.save("protected-1", makeDraft("本地打开中的会话"));
    await storage.save(DRAFT_SESSION_KEY, makeDraft("欢迎页草稿"));
    await storage.save("ask:req-1:q1", makeDraft("Ask 草稿"));

    now += 120_000;
    await storage.save("just-created", makeDraft("刚创建的会话"));

    backend.getAttachmentsCalls = [];
    const pruned = await storage.pruneSessions(new Set(["live-1"]), new Set(["protected-1"]));
    expect(pruned).toEqual(["deleted-1"]);
    expect(backend.getAttachmentsCalls).toEqual([]);
    expect(backend.orphanAttachments()).toEqual([]);
    expect([...backend.drafts.keys()].sort()).toEqual([
      "ask:req-1:q1",
      DRAFT_SESSION_KEY,
      "just-created",
      "live-1",
      "protected-1",
    ]);
  });

  it("纯文本增量更新对带多 MB 附件的草稿执行 10 次保存时附件库写入次数为 0，且配额字节统计准确", async () => {
    let now = 1_000_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, { now: () => now });

    const bigImg = makeImage("img-big", 500_000);
    const bigFile = new File([new Uint8Array(250_000)], "recording.mp4", { type: "video/mp4" });
    const initialDraft = makeDraft("初始正文", {
      images: [bigImg],
      files: [{ id: "f-big", name: "recording.mp4", size: 250_000, blob: bigFile }],
    });

    const firstRes = await storage.save("ses-big", initialDraft);
    expect(firstRes.status).toBe("saved");
    expect(backend.attachmentPutCount).toBe(2);

    // 重置附件写计数器，连续执行 10 次纯文本更新。
    backend.attachmentPutCount = 0;
    backend.attachmentDeleteCount = 0;

    let current = initialDraft;
    for (let i = 1; i <= 10; i += 1) {
      now += 400;
      current = { ...current, text: `连续打字第 ${i} 次` };
      const res = await storage.save("ses-big", current, { textOnly: true });
      expect(res.status).toBe("saved");
    }

    expect(backend.attachmentPutCount).toBe(0);
    expect(backend.attachmentDeleteCount).toBe(0);
    expect(backend.drafts.get("ses-big")?.text).toBe("连续打字第 10 次");
    expect(backend.drafts.get("ses-big")?.bytes).toBe(estimateDraftBytes(current));

    // 重新按单键恢复，正文与多 MB 附件均完好无损。
    const restored = await storage.loadOne("ses-big");
    expect(restored?.draft.text).toBe("连续打字第 10 次");
    expect(restored?.draft.images).toHaveLength(1);
    expect(restored?.draft.images[0].id).toBe("img-big");
    expect(restored?.draft.files).toHaveLength(1);
    expect(restored?.draft.files[0].blob?.size).toBe(250_000);
  });

  it("离散附件变更仅增量写入新增或修改的附件并删除已移除附件，不重复写未改动附件", async () => {
    let now = 2_000_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, { now: () => now });

    const img1 = makeImage("img-1", 10_000);
    const img2 = makeImage("img-2", 10_000);
    await storage.save("ses-diff", makeDraft("含图 #1", { images: [img1] }));
    expect(backend.attachmentPutCount).toBe(1);

    // 新增第二张图：仅写入 img-2，不重写 img-1。
    backend.attachmentPutCount = 0;
    now += 100;
    await storage.save("ses-diff", makeDraft("含图 #1 #2", { images: [img1, img2] }));
    expect(backend.attachmentPutCount).toBe(1);
    expect(backend.attachmentDeleteCount).toBe(0);

    // 原地修改 img-2（如二次编辑草图）：仅重写 img-2，不重写 img-1。
    backend.attachmentPutCount = 0;
    now += 100;
    const img2Updated = makeImage("img-2", 10_000, true);
    await storage.save("ses-diff", makeDraft("含图 #1 #2", { images: [img1, img2Updated] }));
    expect(backend.attachmentPutCount).toBe(1);

    // 删除 img-1：仅删除 img-1 的附件记录，不重写 img-2。
    backend.attachmentPutCount = 0;
    backend.attachmentDeleteCount = 0;
    now += 100;
    await storage.save("ses-diff", makeDraft("仅剩 #1", { images: [img2Updated] }));
    expect(backend.attachmentPutCount).toBe(0);
    expect(backend.attachmentDeleteCount).toBe(1);
    expect(backend.attachments.size).toBe(1);
    expect(backend.orphanAttachments()).toEqual([]);
  });

  it("基准对照：冷启动目录扫描字节数与文本落盘字节数均与附件总体积解耦", async () => {
    const now = 3_000_000;
    const backend = new MemoryDraftBackend();
    const storage = new DraftStorage(backend, {
      now: () => now,
      maxTotalBytes: 64 * 1024 * 1024,
      maxSingleBytes: 32 * 1024 * 1024,
    });

    // 预置 20 条各携带 1 MiB 图片的草稿（总附件载荷 > 20 MiB）。
    const oneMiB = 1024 * 1024;
    let lastDraft!: Draft;
    for (let i = 0; i < 20; i += 1) {
      const draft = makeDraft(`会话 ${i} 的提示词`, { images: [makeImage(`img-${i}`, oneMiB)] });
      if (i === 19) lastDraft = draft;
      await storage.save(`ses-${i}`, draft);
    }

    // 冷启动仅调用 loadCatalog()：不读任何附件，且读取的轻量目录总字节远小于单条附件体积。
    const coldStorage = new DraftStorage(backend, { now: () => now + 1_000 });
    backend.getAttachmentsCalls = [];
    const catalog = await coldStorage.loadCatalog();
    expect(catalog).toHaveLength(20);
    expect(backend.getAttachmentsCalls).toEqual([]);
    expect(backend.lastListLiteBytes).toBeLessThan(16 * 1024); // < 16 KiB vs > 30 MiB 附件

    // 仅加载活跃会话并连续编辑文本：落盘轻量字节远小于单条附件体积且附件库 0 写入。
    await coldStorage.loadOne("ses-19");
    expect(backend.getAttachmentsCalls).toEqual(["ses-19"]);
    backend.attachmentPutCount = 0;
    await coldStorage.save("ses-19", { ...lastDraft, text: "追加一行说明" }, { textOnly: true });
    expect(backend.attachmentPutCount).toBe(0);
    expect(backend.lastPutLiteBytes).toBeLessThan(2 * 1024);
  });

  it("IndexedDbDraftBackend 正确建库、纯文本只开单库事务、断连重连并透传 QuotaExceededError", async () => {
    const fake = createFakeIndexedDb();
    const backend = new IndexedDbDraftBackend(fake.factory);
    const storage = new DraftStorage(backend, { now: () => 1_000 });

    const img = makeImage("i1", 500);
    await storage.save("s1", makeDraft("hello idb", { images: [img] }));
    const loaded = await storage.loadOne("s1");
    expect(loaded?.draft.text).toBe("hello idb");
    expect(loaded?.draft.images).toHaveLength(1);

    // 纯文本更新仅打开 drafts 与 queue-requests 事务，不锁 draft_attachments。
    fake.txScopes.length = 0;
    await storage.save("s1", makeDraft("hello idb v2", { images: [img] }), { textOnly: true });
    expect(fake.txScopes).toEqual([[DRAFTS_STORE_NAME, REQUESTS_STORE_NAME]]);

    // 连接关闭异常自动重连重试一次。
    fake.setFailNextTxWithClosing(true);
    const listed = await backend.listLite();
    expect(listed).toHaveLength(1);
    expect(fake.getOpenCalls()).toBe(2);

    // 事务 onabort 携带 QuotaExceededError 时准确透传识别。
    fake.setAbortNextPutWithQuota(true);
    await expect(backend.putLite(listed[0])).rejects.toSatisfy((err: unknown) =>
      isQuotaExceededError(err),
    );
  });

  it("IndexedDbDraftBackend v1 到 v2 原地升级无损迁移草稿与 #1..#k 图片顺序", async () => {
    const paste = createPaste("p1", "长粘贴块正文");
    const blob = new File(["local-binary"], "demo.bin", { type: "application/octet-stream" });
    const img1 = makeImage("first", 300, true);
    const img2: Attachment = {
      id: "second",
      name: "remote.png",
      source: { Url: "https://example.com/remote.png" },
      sketchUri: "artifact://sketches/v1.json",
    };
    const img3 = makeImage("third", 400, false);

    const v1Draft: Draft = {
      text: `检查 #1 #2 #3 与 ${pasteToken("p1")}`,
      images: [img1, img2, img3],
      files: [
        { id: "f-up", name: "a.ts", size: 42, path: "/repo/a.ts" },
        { id: "f-local", name: "demo.bin", size: 12, blob },
      ],
      pastes: [paste],
    };

    const legacyV1Record: StoredDraftRecord = {
      key: "ses-legacy",
      draft: v1Draft,
      bytes: estimateDraftBytes(v1Draft),
      updatedAt: 50_000,
      expiresAt: 50_000 + DRAFT_TTL_MS,
    };

    const corruptV1Record = {
      key: "ses-corrupt",
      draft: { text: "", images: [], files: [] },
      bytes: 0,
      updatedAt: 50_000,
      expiresAt: 50_000 + DRAFT_TTL_MS,
    };

    const fake = createFakeIndexedDb({
      version: 1,
      drafts: new Map<string, unknown>([
        ["ses-legacy", legacyV1Record],
        ["ses-corrupt", corruptV1Record],
      ]),
    });

    expect(DB_VERSION).toBe(3);
    const backend = new IndexedDbDraftBackend(fake.factory);
    const storage = new DraftStorage(backend, { now: () => 60_000 });

    const catalog = await storage.loadCatalog();
    expect(catalog.map((c) => c.key)).toEqual(["ses-legacy"]);

    // 轻量 drafts 中不应再包含 Base64 载荷，而 draft_attachments 包含迁出的 2 张 Base64 图与 1 个本地 File。
    const migratedLite = fake.draftsData.get("ses-legacy") as StoredDraftLiteRecord;
    expect(migratedLite.text).toBe(v1Draft.text);
    expect(migratedLite.images.map((m) => m.id)).toEqual(["first", "second", "third"]);
    expect(fake.attachmentsData.size).toBe(3);

    // 拼装恢复后与原 v1 草稿及 #1..#3 顺序完全一致。
    const restored = await storage.loadOne("ses-legacy");
    expect(restored?.draft.text).toBe(v1Draft.text);
    expect(restored?.draft.images.map((i) => i.id)).toEqual(["first", "second", "third"]);
    expect(restored?.draft.images[0].sketch?.backgroundImage?.src).toBe(
      img1.sketch?.backgroundImage?.src,
    );
    expect(restored?.draft.images[1].source).toEqual({ Url: "https://example.com/remote.png" });
    expect(restored?.draft.images[1].sketchUri).toBe("artifact://sketches/v1.json");
    expect(restored?.draft.images[2].source).toEqual(img3.source);
    expect(restored?.draft.files).toHaveLength(2);
    expect(restored?.draft.files[0]).toEqual({
      id: "f-up",
      name: "a.ts",
      size: 42,
      path: "/repo/a.ts",
    });
    expect(restored?.draft.files[1].blob?.size).toBe(12);
    expect(restored?.draft.pastes).toEqual([paste]);
    expect(fake.draftsData.has("ses-corrupt")).toBe(false);
    expect(ATTACHMENTS_STORE_NAME).toBe("draft_attachments");
  });
});
