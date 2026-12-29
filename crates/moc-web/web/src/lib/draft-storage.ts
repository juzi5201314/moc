// 输入框草稿的本地 IndexedDB 持久化：
// 支持 TTL 过期清理、按条数与总字节数的 LRU 滚动淘汰、单条超大附件分级降级（优先保正文）
// 以及真实浏览器 QuotaExceededError 下的自动腾挪自愈。

import { nanoid } from "nanoid";
import type { SketchDocument } from "@/components/sketch/types";
import type { TextPaste } from "@/lib/pastes";
import type { Attachment, ComposerFile, Draft } from "@/store/composer";

const DB_NAME = "moc-web-drafts";
const DB_VERSION = 2;
const REQUESTS = "queue-requests";
const STORE_NAME = "drafts";
const UPDATED_AT_INDEX = "by_updated_at";
const ASK_KEY_PREFIX = "ask:";
export const DRAFT_SESSION_KEY = "draft-session";

/** 普通会话草稿（含新建草稿会话）有效期：7 天未编辑自动过期。 */
export const DRAFT_TTL_MS = 7 * 24 * 60 * 60 * 1000;
/** Ask 交互补充草稿有效期：24 小时未编辑自动过期。 */
export const ASK_DRAFT_TTL_MS = 24 * 60 * 60 * 1000;
/** 滚动窗口最大草稿条数：超出后按最近编辑时间淘汰最旧记录。 */
export const MAX_DRAFT_COUNT = 50;
/** 本地草稿总字节软预算（64 MiB）：超出后滚动淘汰最旧草稿。 */
export const MAX_TOTAL_DRAFT_BYTES = 64 * 1024 * 1024;
/** 单条草稿字节上限（32 MiB）：避免单一超大附件把全部其他会话草稿挤空。 */
export const MAX_SINGLE_DRAFT_BYTES = 32 * 1024 * 1024;

export type StoredDraftRecord = {
  key: string;
  revision?: string;
  draft: Draft;
  bytes: number;
  updatedAt: number;
  expiresAt: number;
};

// 草稿对象不可变。跨刷新用修订 ID，不能靠正文相同猜测是否是同一次提交。
const revisions = new WeakMap<Draft, string>();
export function draftRevision(draft: Draft): string {
  const revision = revisions.get(draft) ?? nanoid();
  revisions.set(draft, revision);
  return revision;
}

export type QueueMarker = {
  requestId: string;
  sessionId: string;
  scope: string;
  action: string;
  revision?: string;
  previousRevision?: string;
  draft?: Draft;
  recovered?: boolean;
};

export type DraftDegradeReason = "none" | "files" | "attachments";

export type DraftSaveResult =
  | { status: "saved"; updatedAt: number }
  | { status: "deleted" }
  | { status: "superseded" }
  | { status: "degraded"; reason: Exclude<DraftDegradeReason, "none">; updatedAt: number }
  | { status: "failed"; reason: "quota" | "unavailable" };

/** 底层 KV 存储抽象：生产环境由 IndexedDbDraftBackend 实现，单元测试可注入内存后端。 */
export interface DraftKvBackend {
  getAll(): Promise<StoredDraftRecord[]>;
  get(key: string): Promise<StoredDraftRecord | undefined>;
  put(record: StoredDraftRecord, deleteKeys?: readonly string[]): Promise<void>;
  remove(keys: readonly string[]): Promise<void>;
}

type IndexMeta = {
  bytes: number;
  updatedAt: number;
  expiresAt: number;
};

export type DraftStorageOptions = {
  ttlMs?: number;
  askTtlMs?: number;
  maxCount?: number;
  maxTotalBytes?: number;
  maxSingleBytes?: number;
  now?: () => number;
};

export function isQuotaExceededError(error: unknown): boolean {
  if (!error || typeof error !== "object") return false;
  const candidate = error as { name?: unknown; code?: unknown };
  return (
    candidate.name === "QuotaExceededError" ||
    candidate.name === "NS_ERROR_DOM_QUOTA_REACHED" ||
    candidate.code === 22 ||
    candidate.code === 1014
  );
}

function isClosingConnectionError(error: unknown): boolean {
  if (!error || typeof error !== "object") return false;
  const candidate = error as { name?: unknown };
  return candidate.name === "InvalidStateError";
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/** 仅保留正文里实际引用的大粘贴块，避免保存已删掉仅留供当前撤销栈的载荷。 */
function activePastesForText(
  text: string,
  pastes: readonly TextPaste[] | undefined,
): TextPaste[] | undefined {
  if (!pastes || pastes.length === 0) return undefined;
  const usedIds = new Set<string>();
  for (const match of text.matchAll(/\[paste#([\w-]+)\]/g)) {
    usedIds.add(match[1]);
  }
  if (usedIds.size === 0) return undefined;
  const active = pastes.filter((paste) => usedIds.has(paste.id));
  return active.length > 0 ? active : undefined;
}

/**
 * 清洗准备持久化的草稿：
 * - 剥离瞬态 uploading 标记；已上传文件移除冗余 blob；
 * - Ask 草稿剔除未上传完成的悬空文件，防止刷新后提交按钮永久锁定；
 * - 过滤未被正文引用的残留 pastes；
 * - 清洗后彻底为空时返回 null，触发删除而非写入空记录。
 */
export function sanitizeDraftForStorage(key: string, draft: Draft | undefined): Draft | null {
  if (!draft) return null;
  const text = typeof draft.text === "string" ? draft.text : "";
  const isAsk = key.startsWith(ASK_KEY_PREFIX);
  const images = Array.isArray(draft.images) ? draft.images : [];
  const files: ComposerFile[] = [];
  for (const file of Array.isArray(draft.files) ? draft.files : []) {
    if (file.path) {
      files.push({ id: file.id, name: file.name, size: file.size, path: file.path });
      continue;
    }
    // Ask 附件只在已有会话内即时上传，缺 path 说明上传中断，刷新后无法自动补传。
    if (isAsk) continue;
    if (file.blob) {
      files.push({ id: file.id, name: file.name, size: file.size, blob: file.blob });
    }
  }
  const pastes = activePastesForText(text, draft.pastes);
  if (text.length === 0 && images.length === 0 && files.length === 0) return null;
  return {
    text,
    images,
    files,
    ...(pastes ? { pastes } : {}),
    ...(draft.prompt ? { prompt: draft.prompt } : {}),
  };
}

/** 将 IndexedDB 读回的草稿归一化回内存结构，防御损坏记录与 Blob/File 形态差异。 */
export function restoreDraftFromStorage(raw: unknown): Draft | null {
  if (!isObjectRecord(raw)) return null;
  const text = typeof raw.text === "string" ? raw.text : "";
  const images = Array.isArray(raw.images)
    ? raw.images.filter(
        (item): item is Attachment =>
          isObjectRecord(item) &&
          typeof item.id === "string" &&
          typeof item.name === "string" &&
          isObjectRecord(item.source),
      )
    : [];
  const files: ComposerFile[] = [];
  if (Array.isArray(raw.files)) {
    for (const item of raw.files) {
      if (!isObjectRecord(item) || typeof item.id !== "string" || typeof item.name !== "string") {
        continue;
      }
      const size = typeof item.size === "number" && Number.isFinite(item.size) ? item.size : 0;
      const path = typeof item.path === "string" && item.path.length > 0 ? item.path : undefined;
      let blob: File | undefined;
      if (!path && typeof Blob !== "undefined" && item.blob instanceof Blob) {
        blob =
          typeof File !== "undefined" && !(item.blob instanceof File)
            ? new File([item.blob], item.name, { type: item.blob.type })
            : (item.blob as File);
      }
      if (!path && !blob) continue;
      files.push(
        path
          ? { id: item.id, name: item.name, size, path }
          : { id: item.id, name: item.name, size, blob },
      );
    }
  }
  const pastes = Array.isArray(raw.pastes)
    ? raw.pastes.filter(
        (item): item is TextPaste =>
          isObjectRecord(item) &&
          typeof item.id === "string" &&
          typeof item.content === "string" &&
          typeof item.lines === "number" &&
          typeof item.characters === "number" &&
          typeof item.preview === "string",
      )
    : undefined;
  const activePastes = activePastesForText(text, pastes);
  if (text.length === 0 && images.length === 0 && files.length === 0) return null;
  const prompt =
    isObjectRecord(raw.prompt) && Array.isArray(raw.prompt.order)
      ? { order: raw.prompt.order, mode: raw.prompt.mode === "ask" ? ("ask" as const) : undefined }
      : undefined;
  return {
    text,
    images,
    files,
    ...(activePastes ? { pastes: activePastes } : {}),
    ...(prompt ? { prompt } : {}),
  };
}

function estimateSketchBytes(sketch: SketchDocument): number {
  let bytes = 256;
  if (sketch.title) bytes += sketch.title.length * 2;
  if (sketch.backgroundImage) bytes += sketch.backgroundImage.src.length + 128;
  for (const el of sketch.elements) {
    bytes += 160;
    if (el.kind === "stroke") bytes += el.points.length * 24;
    else if (el.kind === "image") bytes += el.src.length;
    else if (el.kind === "text") bytes += el.text.length * 2;
    else if (el.kind === "box") {
      if (el.boundText) bytes += el.boundText.text.length * 2;
      if (el.sublabel) bytes += el.sublabel.length * 2;
    } else if (el.kind === "frame" && el.title) {
      bytes += el.title.length * 2;
    } else if (el.kind === "line") {
      if (el.points) bytes += el.points.length * 16;
      if (el.label) bytes += el.label.text.length * 2;
    }
  }
  return bytes;
}

function estimateImageBytes(image: Attachment): number {
  let bytes = 128 + image.name.length * 2;
  if ("Url" in image.source) {
    bytes += image.source.Url.length * 2;
  } else {
    // Base64 字符串在结构化克隆中按 ASCII/UTF-16 存放，按 length * 1.5 做稳健估算。
    bytes +=
      Math.ceil(image.source.Base64.data.length * 1.5) + image.source.Base64.media_type.length * 2;
  }
  if (image.comment) {
    bytes +=
      128 +
      image.comment.text.length * 2 +
      image.comment.name.length * 2 +
      image.comment.origin.length * 2;
  }
  if (image.sketch) {
    bytes += estimateSketchBytes(image.sketch);
  }
  if (image.sketchUri) {
    bytes += image.sketchUri.length * 2;
  }
  return bytes;
}

function estimateFileBytes(file: ComposerFile): number {
  const meta = 128 + file.name.length * 2 + (file.path ? file.path.length * 2 : 0);
  return file.blob ? meta + file.blob.size : meta;
}

/** 线性估算草稿存储体积（零 JSON.stringify 分配，避免大 Base64/File 造成主线程卡顿）。 */
export function estimateDraftBytes(draft: Draft): number {
  let bytes = 64 + draft.text.length * 2;
  if (draft.pastes) {
    for (const paste of draft.pastes) {
      bytes += 128 + paste.content.length * 2 + paste.preview.length * 2;
    }
  }
  for (const image of draft.images) bytes += estimateImageBytes(image);
  for (const file of draft.files) bytes += estimateFileBytes(file);
  return bytes;
}

function stripBlobFilesToFit(
  draft: Draft,
  maxBytes: number,
): { draft: Draft; bytes: number; droppedAny: boolean } {
  const bytes = estimateDraftBytes(draft);
  if (bytes <= maxBytes) return { draft, bytes, droppedAny: false };

  const blobIndices = draft.files
    .map((file, index) => ({ index, size: file.blob && !file.path ? estimateFileBytes(file) : 0 }))
    .filter((entry) => entry.size > 0)
    .sort((a, b) => b.size - a.size);

  if (blobIndices.length === 0) return { draft, bytes, droppedAny: false };

  const dropped = new Set<number>();
  let currentBytes = bytes;
  for (const entry of blobIndices) {
    if (currentBytes <= maxBytes) break;
    dropped.add(entry.index);
    currentBytes -= entry.size;
  }
  const files = draft.files.filter((_, index) => !dropped.has(index));
  const next: Draft = { ...draft, files };
  return { draft: next, bytes: estimateDraftBytes(next), droppedAny: dropped.size > 0 };
}

/**
 * 在预算内对单条草稿逐级瘦身，始终优先保留正文、粘贴块与已上传文件路径：
 * 1. 按体积从大到小剥离未上传本地 File blob；
 * 2. 剥离图片附带的矢量草图源（保留可发送渲染图与 #N 序号）；
 * 3. 从尾部裁剪大图，仅保留连续前缀 [0..k) 以保证 #1..#k 序号不发生错位；
 * 4. 极端配额紧张时剥离超大 pastes，保底留下纯正文。
 */
export function fitDraftToBudget(
  draft: Draft,
  maxBytes: number,
): { draft: Draft; bytes: number; degraded: DraftDegradeReason } | null {
  const initialBytes = estimateDraftBytes(draft);
  if (initialBytes <= maxBytes) {
    return { draft, bytes: initialBytes, degraded: "none" };
  }

  let degraded: DraftDegradeReason = "none";
  const afterFiles = stripBlobFilesToFit(draft, maxBytes);
  let current = afterFiles.draft;
  let currentBytes = afterFiles.bytes;
  if (afterFiles.droppedAny) degraded = "files";

  if (currentBytes <= maxBytes) {
    return isDraftEmpty(current) ? null : { draft: current, bytes: currentBytes, degraded };
  }

  // 阶段 2a：去掉图片上的矢量草图源，保留图片本身与序号。
  if (current.images.some((image) => image.sketch)) {
    const withoutSketch = current.images.map((image) => {
      if (!image.sketch) return image;
      const { sketch: _dropped, ...rest } = image;
      return rest;
    });
    current = { ...current, images: withoutSketch };
    currentBytes = estimateDraftBytes(current);
    degraded = "attachments";
    if (currentBytes <= maxBytes) {
      return isDraftEmpty(current) ? null : { draft: current, bytes: currentBytes, degraded };
    }
  }

  // 阶段 2b：从尾部裁剪图片（保留连续前缀以保证 #1..#k 引用序号不错位）。
  if (current.images.length > 0) {
    const kept = [...current.images];
    while (kept.length > 0 && currentBytes > maxBytes) {
      const removed = kept.pop();
      if (removed) currentBytes -= estimateImageBytes(removed);
    }
    current = { ...current, images: kept };
    currentBytes = estimateDraftBytes(current);
    degraded = "attachments";
    if (currentBytes <= maxBytes) {
      return isDraftEmpty(current) ? null : { draft: current, bytes: currentBytes, degraded };
    }
  }

  // 阶段 3：保底仅保留正文 + 已上传文件路径（必要时去掉超大 pastes）。
  if (current.pastes && current.pastes.length > 0) {
    const { pastes: _droppedPastes, ...textOnly } = current;
    current = textOnly;
    currentBytes = estimateDraftBytes(current);
    degraded = "attachments";
    if (currentBytes <= maxBytes) {
      return isDraftEmpty(current) ? null : { draft: current, bytes: currentBytes, degraded };
    }
  }

  // 即使超出单条软上限，纯文本草稿也直接尝试写入（交由浏览器实际配额决定），绝不无故丢正文。
  if (isDraftEmpty(current)) return null;
  return { draft: current, bytes: currentBytes, degraded };
}

/** 遇到真实 QuotaExceededError 时为当前草稿构造逐级降级候选，最后至少保住正文。 */
function buildQuotaFallbackCandidates(
  draft: Draft,
): Array<{ draft: Draft; reason: Exclude<DraftDegradeReason, "none"> }> {
  const candidates: Array<{ draft: Draft; reason: Exclude<DraftDegradeReason, "none"> }> = [];
  const uploadedFiles = draft.files.filter((file) => Boolean(file.path));
  const hasBlobFiles = uploadedFiles.length < draft.files.length;

  let current = draft;
  if (hasBlobFiles) {
    current = { ...current, files: uploadedFiles };
    if (!isDraftEmpty(current)) {
      candidates.push({ draft: current, reason: "files" });
    }
  }

  if (current.images.some((image) => image.sketch)) {
    const withoutSketch = current.images.map((image) => {
      if (!image.sketch) return image;
      const { sketch: _dropped, ...rest } = image;
      return rest;
    });
    current = { ...current, images: withoutSketch };
    if (!isDraftEmpty(current)) {
      candidates.push({ draft: current, reason: "attachments" });
    }
  }

  if (current.images.length > 0) {
    current = { ...current, images: [] };
    if (!isDraftEmpty(current)) {
      candidates.push({ draft: current, reason: "attachments" });
    }
  }

  if (current.pastes && current.pastes.length > 0) {
    const { pastes: _droppedPastes, ...textOnly } = current;
    current = textOnly;
    if (!isDraftEmpty(current)) {
      candidates.push({ draft: current, reason: "attachments" });
    }
  }

  return candidates;
}

function isDraftEmpty(draft: Draft): boolean {
  return draft.text.length === 0 && draft.images.length === 0 && draft.files.length === 0;
}

/** 浏览器原生 IndexedDB 存储后端。 */
export class IndexedDbDraftBackend implements DraftKvBackend {
  private readonly factory: IDBFactory;
  private readonly dbName: string;
  private dbPromise: Promise<IDBDatabase> | null = null;

  constructor(factory: IDBFactory, dbName = DB_NAME) {
    this.factory = factory;
    this.dbName = dbName;
  }

  private open(): Promise<IDBDatabase> {
    if (this.dbPromise) return this.dbPromise;
    const promise = new Promise<IDBDatabase>((resolve, reject) => {
      let request: IDBOpenDBRequest;
      try {
        request = this.factory.open(this.dbName, DB_VERSION);
      } catch (error) {
        reject(error);
        return;
      }
      request.onupgradeneeded = () => {
        const db = request.result;
        if (!db.objectStoreNames.contains(REQUESTS)) {
          const marks = db.createObjectStore(REQUESTS, { keyPath: "requestId" });
          marks.createIndex("session", ["scope", "sessionId"]);
        }
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          const store = db.createObjectStore(STORE_NAME, { keyPath: "key" });
          store.createIndex(UPDATED_AT_INDEX, "updatedAt", { unique: false });
        }
      };
      request.onsuccess = () => {
        const db = request.result;
        db.onversionchange = () => {
          db.close();
          if (this.dbPromise === promise) this.dbPromise = null;
        };
        db.onclose = () => {
          if (this.dbPromise === promise) this.dbPromise = null;
        };
        resolve(db);
      };
      request.onerror = () => {
        if (this.dbPromise === promise) this.dbPromise = null;
        reject(request.error ?? new Error("IndexedDB open failed"));
      };
      request.onblocked = () => {
        if (this.dbPromise === promise) this.dbPromise = null;
        reject(new Error("IndexedDB open blocked"));
      };
    });
    this.dbPromise = promise;
    return promise;
  }

  private async run<T>(
    mode: IDBTransactionMode,
    executor: (store: IDBObjectStore) => Promise<T>,
  ): Promise<T> {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      const db = await this.open();
      try {
        return await this.runTransaction(db, mode, executor);
      } catch (error) {
        if (attempt === 0 && isClosingConnectionError(error)) {
          this.dbPromise = null;
          continue;
        }
        throw error;
      }
    }
    throw new Error("IndexedDB transaction failed");
  }

  private runTransaction<T>(
    db: IDBDatabase,
    mode: IDBTransactionMode,
    executor: (store: IDBObjectStore) => Promise<T>,
    journal = false,
  ): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const tx = db.transaction(journal ? [STORE_NAME, REQUESTS] : STORE_NAME, mode);
      const store = tx.objectStore(STORE_NAME);
      let settled = false;
      let txCompleted = false;
      let executorDone = false;
      let resultValue: T;

      const tryResolve = () => {
        if (settled || !txCompleted || !executorDone) return;
        settled = true;
        resolve(resultValue);
      };

      const fail = (error: unknown) => {
        if (settled) return;
        settled = true;
        reject(error);
      };

      tx.oncomplete = () => {
        txCompleted = true;
        tryResolve();
      };
      tx.onabort = () => {
        fail(tx.error ?? new DOMException("Transaction aborted", "AbortError"));
      };
      tx.onerror = () => {
        fail(tx.error ?? new Error("IndexedDB transaction error"));
      };

      void executor(store).then(
        (value) => {
          resultValue = value;
          executorDone = true;
          tryResolve();
        },
        (error) => {
          try {
            tx.abort();
          } catch {
            // 事务可能已自行中止。
          }
          fail(error);
        },
      );
    });
  }

  async markers(scope: string, sessionId: string): Promise<QueueMarker[]> {
    return this.runTransaction(
      await this.open(),
      "readonly",
      (store) =>
        requestToPromise(
          store.transaction.objectStore(REQUESTS).index("session").getAll([scope, sessionId]),
        ),
      true,
    );
  }

  /** 待核对副本不参加普通草稿的 TTL、降级或淘汰。仅移走正在提交的那一版。 */
  async stage(marker: QueueMarker): Promise<void> {
    return this.runTransaction(
      await this.open(),
      "readwrite",
      async (store) => {
        const marks = store.transaction.objectStore(REQUESTS);
        marks.add(marker);
        if (!marker.revision) return;
        const current: StoredDraftRecord | undefined = await requestToPromise(
          store.get(marker.sessionId),
        );
        // 即使另一标签页的防抖写入晚于回执，也不能复活已提交的修订。
        // 仅保留最近 256 个修订号；不写正文，也不加入待核对索引。
        const requestId = `retired:${marker.sessionId}`;
        const retired: { revisions: string[] } | undefined = await requestToPromise(
          marks.get(requestId),
        );
        const revisions = [...(retired?.revisions ?? []), marker.revision];
        if (marker.previousRevision) revisions.push(marker.previousRevision);
        marks.put({ requestId, revisions: revisions.slice(-256) });
        if (current?.revision && revisions.includes(current.revision))
          store.delete(marker.sessionId);
      },
      true,
    );
  }

  /** 撤回/拒绝的副本与回执一起结算。有新输入时保留为独立取回稿。 */
  async settle(
    marker: QueueMarker,
    recover: boolean,
    editorEmpty: boolean,
  ): Promise<"done" | "installed" | "separate"> {
    return this.runTransaction(
      await this.open(),
      "readwrite",
      async (store) => {
        const marks = store.transaction.objectStore(REQUESTS);
        if (!(await requestToPromise(marks.getKey(marker.requestId)))) return "done";
        const draft = marker.draft;
        if (recover && draft) {
          if (!editorEmpty || (await requestToPromise(store.getKey(marker.sessionId)))) {
            marks.put({ ...marker, recovered: true });
            return "separate";
          }
          const now = Date.now();
          store.put({
            key: marker.sessionId,
            draft,
            revision: draftRevision(draft),
            bytes: estimateDraftBytes(draft),
            updatedAt: now,
            expiresAt: now + DRAFT_TTL_MS,
          });
        }
        marks.delete(marker.requestId);
        return recover && draft ? "installed" : "done";
      },
      true,
    );
  }
  getAll(): Promise<StoredDraftRecord[]> {
    return this.run(
      "readonly",
      (store) => requestToPromise(store.getAll()) as Promise<StoredDraftRecord[]>,
    );
  }

  get(key: string): Promise<StoredDraftRecord | undefined> {
    return this.run(
      "readonly",
      (store) => requestToPromise(store.get(key)) as Promise<StoredDraftRecord | undefined>,
    );
  }

  async put(record: StoredDraftRecord, deleteKeys: readonly string[] = []): Promise<void> {
    return this.runTransaction(
      await this.open(),
      "readwrite",
      async (store) => {
        if (record.revision) {
          const retired = await requestToPromise(
            store.transaction.objectStore(REQUESTS).get(`retired:${record.key}`),
          );
          if (retired?.revisions.includes(record.revision)) return;
        }
        for (const key of deleteKeys) {
          store.delete(key);
        }
        await requestToPromise(store.put(record));
      },
      true,
    );
  }

  remove(keys: readonly string[]): Promise<void> {
    if (keys.length === 0) return Promise.resolve();
    return this.run("readwrite", async (store) => {
      for (const key of keys) {
        store.delete(key);
      }
    });
  }
}

function requestToPromise<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("IndexedDB request failed"));
  });
}

/** 检测并创建默认浏览器 IndexedDB 后端；环境不可用时返回 null（优雅退化回纯内存）。 */
export function createIndexedDbDraftBackend(dbName = DB_NAME): IndexedDbDraftBackend | null {
  try {
    if (typeof indexedDB === "undefined" || !indexedDB) return null;
    return new IndexedDbDraftBackend(indexedDB, dbName);
  } catch {
    return null;
  }
}

/**
 * 草稿持久化核心引擎：
 * - 串行执行每个写入操作并通过 keyVersion 防止旧写入覆盖更新后的删除/编辑；
 * - 维护内存目录索引，减少常规写入时的全表扫描；
 * - 统一管理 TTL 过期、条数/字节数滚动淘汰与 QuotaExceededError 自愈。
 */
export class DraftStorage {
  private readonly backend: DraftKvBackend;
  private readonly ttlMs: number;
  private readonly askTtlMs: number;
  private readonly maxCount: number;
  private readonly maxTotalBytes: number;
  private readonly maxSingleBytes: number;
  private readonly now: () => number;

  /** 内存目录镜像：记录已知持久化的草稿元数据，便于 O(N log N) 极速计算滚动淘汰。 */
  private readonly index = new Map<string, IndexMeta>();
  private indexLoaded = false;
  /** 只记录尚未出队的最新写操作。串行队列取到它时，旧任务已全部结束。 */
  private readonly keyVersions = new Map<string, number>();
  private queue: Promise<void> = Promise.resolve();

  constructor(backend: DraftKvBackend, options: DraftStorageOptions = {}) {
    this.backend = backend;
    this.ttlMs = options.ttlMs ?? DRAFT_TTL_MS;
    this.askTtlMs = options.askTtlMs ?? ASK_DRAFT_TTL_MS;
    this.maxCount = Math.max(1, options.maxCount ?? MAX_DRAFT_COUNT);
    this.maxTotalBytes = Math.max(1024, options.maxTotalBytes ?? MAX_TOTAL_DRAFT_BYTES);
    this.maxSingleBytes = Math.min(
      this.maxTotalBytes,
      Math.max(1024, options.maxSingleBytes ?? MAX_SINGLE_DRAFT_BYTES),
    );
    this.now = options.now ?? (() => Date.now());
  }

  private ttlForKey(key: string): number {
    return key.startsWith(ASK_KEY_PREFIX) ? this.askTtlMs : this.ttlMs;
  }

  private bumpVersion(key: string): number {
    const next = (this.keyVersions.get(key) ?? 0) + 1;
    this.keyVersions.set(key, next);
    return next;
  }

  private enqueue<T>(task: () => Promise<T>): Promise<T> {
    const next = this.queue.then(task, task);
    this.queue = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  }

  private syncIndexFromRecords(records: readonly StoredDraftRecord[]): void {
    this.index.clear();
    for (const record of records) {
      if (!isObjectRecord(record) || typeof record.key !== "string") continue;
      const updatedAt = typeof record.updatedAt === "number" ? record.updatedAt : 0;
      const expiresAt = typeof record.expiresAt === "number" ? record.expiresAt : 0;
      const bytes =
        typeof record.bytes === "number" && Number.isFinite(record.bytes) ? record.bytes : 0;
      this.index.set(record.key, { bytes, updatedAt, expiresAt });
    }
    this.indexLoaded = true;
  }

  private async ensureIndexLoaded(): Promise<void> {
    if (this.indexLoaded) return;
    const records = await this.backend.getAll();
    this.syncIndexFromRecords(records);
  }

  /** 启动恢复：返回全部未过期且符合预算的草稿，并清理过期/损坏/超预算的旧记录。 */
  loadAll(): Promise<StoredDraftRecord[]> {
    return this.enqueue(async () => {
      let rawRecords: StoredDraftRecord[];
      try {
        rawRecords = await this.backend.getAll();
      } catch {
        return [];
      }
      const now = this.now();
      const valid: StoredDraftRecord[] = [];
      const toDelete: string[] = [];

      for (const record of rawRecords) {
        if (!isObjectRecord(record) || typeof record.key !== "string") continue;
        const expiresAt = typeof record.expiresAt === "number" ? record.expiresAt : 0;
        if (expiresAt <= now) {
          toDelete.push(record.key);
          continue;
        }
        const restored = restoreDraftFromStorage(record.draft);
        if (!restored) {
          toDelete.push(record.key);
          continue;
        }
        const updatedAt = typeof record.updatedAt === "number" ? record.updatedAt : now;
        const bytes =
          typeof record.bytes === "number" && record.bytes > 0
            ? record.bytes
            : estimateDraftBytes(restored);
        valid.push({ key: record.key, draft: restored, bytes, updatedAt, expiresAt });
        if (record.revision) revisions.set(restored, record.revision);
      }

      // 按最近编辑时间降序保留最新一批，超条数或总预算的旧记录立即滚动淘汰。
      valid.sort((a, b) => b.updatedAt - a.updatedAt);
      const kept: StoredDraftRecord[] = [];
      let totalBytes = 0;
      for (const record of valid) {
        const withinCount = kept.length < this.maxCount;
        const withinBytes = kept.length === 0 || totalBytes + record.bytes <= this.maxTotalBytes;
        if (withinCount && withinBytes) {
          kept.push(record);
          totalBytes += record.bytes;
        } else {
          toDelete.push(record.key);
        }
      }

      this.syncIndexFromRecords(kept);
      if (toDelete.length > 0) {
        await this.backend.remove(toDelete).catch(() => undefined);
      }
      return kept;
    });
  }

  /** 读取单条有效草稿（用于多标签页同步）；已过期则顺手删除并返回 null。 */
  loadOne(key: string): Promise<StoredDraftRecord | null> {
    return this.enqueue(async () => {
      try {
        const record = await this.backend.get(key);
        if (!record) {
          this.index.delete(key);
          return null;
        }
        const now = this.now();
        const restored = record.expiresAt > now ? restoreDraftFromStorage(record.draft) : null;
        if (!restored) {
          this.index.delete(key);
          await this.backend.remove([key]).catch(() => undefined);
          return null;
        }
        const bytes =
          typeof record.bytes === "number" && record.bytes > 0
            ? record.bytes
            : estimateDraftBytes(restored);
        if (record.revision) revisions.set(restored, record.revision);
        const normalized: StoredDraftRecord = {
          key: record.key,
          draft: restored,
          bytes,
          updatedAt: record.updatedAt,
          expiresAt: record.expiresAt,
        };
        this.index.set(key, {
          bytes,
          updatedAt: normalized.updatedAt,
          expiresAt: normalized.expiresAt,
        });
        return normalized;
      } catch {
        return null;
      }
    });
  }

  /** 保存草稿（空草稿自动转删除）；包含过期清理、滚动淘汰与 QuotaExceededError 自愈。 */
  save(key: string, draft: Draft | undefined): Promise<DraftSaveResult> {
    const cleaned = sanitizeDraftForStorage(key, draft);
    if (!cleaned) {
      return this.remove([key]).then(() => ({ status: "deleted" as const }));
    }
    const version = this.bumpVersion(key);
    return this.enqueue(async (): Promise<DraftSaveResult> => {
      if (this.keyVersions.get(key) !== version) {
        return { status: "superseded" };
      }
      this.keyVersions.delete(key);

      try {
        await this.ensureIndexLoaded();
      } catch {
        return { status: "failed", reason: "unavailable" };
      }

      // 撤回的结构化提示必须整条可重发，不能退化为可能执行的命令或纯文字。
      const fitted = cleaned.prompt
        ? { draft: cleaned, bytes: estimateDraftBytes(cleaned), degraded: "none" as const }
        : fitDraftToBudget(cleaned, this.maxSingleBytes);
      if (!fitted) {
        await this.backend.remove([key]).catch(() => undefined);
        this.index.delete(key);
        return { status: "deleted" };
      }

      const updatedAt = this.now();
      const expiresAt = updatedAt + this.ttlForKey(key);
      const record: StoredDraftRecord = {
        key,
        revision: draft && draftRevision(draft),
        draft: fitted.draft,
        bytes: fitted.bytes,
        updatedAt,
        expiresAt,
      };

      const evicted = this.planEvictions(key, record.bytes, updatedAt);
      try {
        await this.backend.put(record, evicted);
        for (const oldKey of evicted) this.index.delete(oldKey);
        this.index.set(key, { bytes: record.bytes, updatedAt, expiresAt });
        return fitted.degraded === "none"
          ? { status: "saved", updatedAt }
          : { status: "degraded", reason: fitted.degraded, updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) {
          return { status: "failed", reason: "unavailable" };
        }
        return this.recoverFromQuota(record, fitted.degraded);
      }
    });
  }

  /**
   * 真实浏览器配额不足时的自愈流程：
   * 1. 重读库内真实记录，清除全部已过期项；
   * 2. 按最旧优先分批淘汰其余草稿并重试写入（O(log N) 轮）；
   * 3. 其余草稿全部清空仍放不下时，对当前草稿逐级瘦身并重试，死守正文。
   */
  private async recoverFromQuota(
    record: StoredDraftRecord,
    initialDegraded: DraftDegradeReason,
  ): Promise<DraftSaveResult> {
    let allRecords: StoredDraftRecord[];
    try {
      allRecords = await this.backend.getAll();
      this.syncIndexFromRecords(allRecords);
    } catch {
      return { status: "failed", reason: "unavailable" };
    }

    const now = record.updatedAt;
    const expiredKeys: string[] = [];
    const others: StoredDraftRecord[] = [];
    for (const item of allRecords) {
      if (item.key === record.key) continue;
      if (item.expiresAt <= now) expiredKeys.push(item.key);
      else others.push(item);
    }

    if (expiredKeys.length > 0) {
      try {
        await this.backend.put(record, expiredKeys);
        for (const oldKey of expiredKeys) this.index.delete(oldKey);
        this.index.set(record.key, {
          bytes: record.bytes,
          updatedAt: record.updatedAt,
          expiresAt: record.expiresAt,
        });
        return initialDegraded === "none"
          ? { status: "saved", updatedAt: record.updatedAt }
          : { status: "degraded", reason: initialDegraded, updatedAt: record.updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) return { status: "failed", reason: "unavailable" };
        // 即使本次联合写失败，也先把过期记录单独删掉释放空间。
        await this.backend.remove(expiredKeys).catch(() => undefined);
        for (const oldKey of expiredKeys) this.index.delete(oldKey);
      }
    }

    // 按最近编辑时间升序淘汰其他草稿，每轮清掉最旧的一半（至少 1 条），避免逐条重试太慢。
    others.sort((a, b) => a.updatedAt - b.updatedAt);
    let offset = 0;
    while (offset < others.length) {
      const remaining = others.length - offset;
      const batchSize = Math.max(1, Math.ceil(remaining / 2));
      const batchKeys = others.slice(offset, offset + batchSize).map((item) => item.key);
      offset += batchSize;
      await this.backend.remove(batchKeys).catch(() => undefined);
      for (const oldKey of batchKeys) this.index.delete(oldKey);

      try {
        await this.backend.put(record);
        this.index.set(record.key, {
          bytes: record.bytes,
          updatedAt: record.updatedAt,
          expiresAt: record.expiresAt,
        });
        return initialDegraded === "none"
          ? { status: "saved", updatedAt: record.updatedAt }
          : { status: "degraded", reason: initialDegraded, updatedAt: record.updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) return { status: "failed", reason: "unavailable" };
      }
    }

    // 若同 key 原本已有较大旧记录，先删除释放底层写时复制空间再重试一次完整写入。
    if (allRecords.some((item) => item.key === record.key)) {
      await this.backend.remove([record.key]).catch(() => undefined);
      this.index.delete(record.key);
      try {
        await this.backend.put(record);
        this.index.set(record.key, {
          bytes: record.bytes,
          updatedAt: record.updatedAt,
          expiresAt: record.expiresAt,
        });
        return initialDegraded === "none"
          ? { status: "saved", updatedAt: record.updatedAt }
          : { status: "degraded", reason: initialDegraded, updatedAt: record.updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) return { status: "failed", reason: "unavailable" };
      }
    }

    // 其他草稿全清空仍报配额不足：当前草稿自身超配额，逐级裁剪并保底保存正文。
    if (record.draft.prompt) return { status: "failed", reason: "quota" };
    for (const candidate of buildQuotaFallbackCandidates(record.draft)) {
      const shrunk: StoredDraftRecord = {
        ...record,
        draft: candidate.draft,
        bytes: estimateDraftBytes(candidate.draft),
      };
      try {
        await this.backend.put(shrunk);
        this.index.set(shrunk.key, {
          bytes: shrunk.bytes,
          updatedAt: shrunk.updatedAt,
          expiresAt: shrunk.expiresAt,
        });
        return {
          status: "degraded",
          reason: initialDegraded === "attachments" ? "attachments" : candidate.reason,
          updatedAt: shrunk.updatedAt,
        };
      } catch (error) {
        if (!isQuotaExceededError(error)) return { status: "failed", reason: "unavailable" };
      }
    }

    return { status: "failed", reason: "quota" };
  }

  /** 根据内存目录规划需要同步删除的过期项与超出条数/总字节预算的最旧草稿。 */
  private planEvictions(incomingKey: string, incomingBytes: number, now: number): string[] {
    const toEvict: string[] = [];
    const activeOthers: Array<{ key: string; bytes: number; updatedAt: number }> = [];
    let totalBytes = incomingBytes;

    for (const [key, meta] of this.index.entries()) {
      if (key === incomingKey) continue;
      if (meta.expiresAt <= now) {
        toEvict.push(key);
        continue;
      }
      activeOthers.push({ key, bytes: meta.bytes, updatedAt: meta.updatedAt });
      totalBytes += meta.bytes;
    }

    const needCountEvict = activeOthers.length + 1 > this.maxCount;
    const needByteEvict = totalBytes > this.maxTotalBytes;
    if (!needCountEvict && !needByteEvict) return toEvict;

    activeOthers.sort((a, b) => a.updatedAt - b.updatedAt);
    let keptCount = activeOthers.length + 1;
    for (const item of activeOthers) {
      if (keptCount <= this.maxCount && totalBytes <= this.maxTotalBytes) break;
      toEvict.push(item.key);
      keptCount -= 1;
      totalBytes -= item.bytes;
    }
    return toEvict;
  }

  /** 删除指定草稿键。 */
  remove(keys: readonly string[]): Promise<void> {
    if (keys.length === 0) return Promise.resolve();
    const versions = keys.map((key) => [key, this.bumpVersion(key)] as const);
    return this.enqueue(async () => {
      const activeKeys = versions
        .filter(([key, version]) => this.keyVersions.get(key) === version)
        .map(([key]) => key);
      if (activeKeys.length === 0) return;
      for (const key of activeKeys) {
        this.keyVersions.delete(key);
        this.index.delete(key);
      }
      await this.backend.remove(activeKeys).catch(() => undefined);
    });
  }

  /** 清扫已过期的草稿，返回被清理的键列表（可用于同步清理长驻页面的内存状态）。 */
  sweepExpired(): Promise<string[]> {
    return this.enqueue(async () => {
      try {
        await this.ensureIndexLoaded();
      } catch {
        return [];
      }
      const now = this.now();
      const expired: string[] = [];
      for (const [key, meta] of this.index.entries()) {
        if (meta.expiresAt <= now) expired.push(key);
      }
      if (expired.length === 0) return [];
      for (const key of expired) this.index.delete(key);
      await this.backend.remove(expired).catch(() => undefined);
      return expired;
    });
  }

  /**
   * 清理已从服务端删除的孤儿会话草稿：
   * 保留 `draft-session`、`ask:*`、仍存在的会话以及调用方保护中的键，
   * 且不误删刚刚（60 秒内）写入的记录，防止列表刷新稍滞后于新建会话。
   */
  pruneSessions(
    liveSessionIds: ReadonlySet<string>,
    protectedKeys: ReadonlySet<string> = new Set(),
    recentGraceMs = 60_000,
  ): Promise<string[]> {
    return this.enqueue(async () => {
      try {
        await this.ensureIndexLoaded();
      } catch {
        return [];
      }
      const now = this.now();
      const stale: string[] = [];
      for (const [key, meta] of this.index.entries()) {
        if (key === DRAFT_SESSION_KEY || key.startsWith(ASK_KEY_PREFIX)) continue;
        if (liveSessionIds.has(key) || protectedKeys.has(key)) continue;
        if (now - meta.updatedAt < recentGraceMs) continue;
        stale.push(key);
      }
      if (stale.length === 0) return [];
      for (const key of stale) this.index.delete(key);
      await this.backend.remove(stale).catch(() => undefined);
      return stale;
    });
  }

  /** 仅用于内部同步内存目录（跨标签页收到删除通知时避免脏目录）。 */
  forgetFromIndex(keys: readonly string[]): void {
    for (const key of keys) this.index.delete(key);
  }
}
