// 输入框草稿的本地 IndexedDB 持久化：
// v3 将轻量草稿文本/元数据（drafts）、大体积附件载荷（draft_attachments）与队列核对副本（queue-requests）分库存储，
// 支持 v1/v2->v3 无损原地迁移、按活跃会话懒加载、纯文本零附件写放大、TTL 过期清理、
// 按条数与总字节数的 LRU 滚动淘汰、单条超大附件分级降级（优先保正文）
// 以及真实浏览器 QuotaExceededError 下的自动腾挪自愈。

import { nanoid } from "nanoid";
import type { SketchDocument } from "@/components/sketch/types";
import type { ImageComment } from "@/lib/image-attachments";
import type { TextPaste } from "@/lib/pastes";
import type { ImageSource } from "@/protocol/types";
import type { Attachment, ComposerFile, Draft } from "@/store/composer";

const DB_NAME = "moc-web-drafts";
export const DB_VERSION = 3;
export const REQUESTS_STORE_NAME = "queue-requests";
export const DRAFTS_STORE_NAME = "drafts";
export const ATTACHMENTS_STORE_NAME = "draft_attachments";
const UPDATED_AT_INDEX = "by_updated_at";
export const DRAFT_KEY_INDEX = "by_draft_key";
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

/** 完整拼装后的草稿记录（供启动/切换会话恢复与测试使用）。 */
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

/** 轻量图片附件清单：仅存元数据与外键引用，大体积 Base64 与矢量草图存放在 draft_attachments。 */
export type StoredImageManifest = {
  id: string;
  name: string;
  /** Url 类型图片体积轻量，可直接内联。 */
  sourceUrl?: string;
  /** 指向 draft_attachments 的载荷键（Base64 图片或含 sketch 的图片）。 */
  attachmentKey?: string;
  comment?: ImageComment;
  sketchUri?: string;
  /** 该图片含载荷的估算字节数，用于纯文本增量更新时 O(1) 重算总字节预算。 */
  bytes: number;
};

/** 轻量文件附件清单：已上传文件仅存 path，未上传本地 File Blob 存放在 draft_attachments。 */
export type StoredFileManifest = {
  id: string;
  name: string;
  size: number;
  path?: string;
  /** 指向 draft_attachments 的本地 File Blob 载荷键。 */
  attachmentKey?: string;
  /** 该文件含载荷的估算字节数。 */
  bytes: number;
};

/** 存放在轻量 `drafts` 对象库中的记录结构（不含任何多 MB 附件载荷）。 */
export type StoredDraftLiteRecord = {
  key: string;
  revision?: string;
  text: string;
  pastes?: TextPaste[];
  prompt?: Draft["prompt"];
  images: StoredImageManifest[];
  files: StoredFileManifest[];
  bytes: number;
  updatedAt: number;
  expiresAt: number;
};

/** 存放在独立 `draft_attachments` 对象库中的附件载荷记录。 */
export type StoredAttachmentRecord =
  | {
      attachmentKey: string;
      draftKey: string;
      kind: "image";
      id: string;
      source?: ImageSource;
      sketch?: SketchDocument;
    }
  | {
      attachmentKey: string;
      draftKey: string;
      kind: "file";
      id: string;
      blob: Blob;
    };

/** 轻量目录条目：启动阶段仅扫描 drafts 对象库即可构建过期与配额视图。 */
export type DraftCatalogEntry = {
  key: string;
  bytes: number;
  updatedAt: number;
  expiresAt: number;
};

export type DraftAttachmentMutation = {
  /** 需要新增或覆写的附件载荷。 */
  put?: readonly StoredAttachmentRecord[];
  /** 需要删除的旧附件键。 */
  deleteKeys?: readonly string[];
};

export type DraftPutLiteOptions = {
  attachments?: DraftAttachmentMutation;
  deleteDraftKeys?: readonly string[];
};

export type DraftDegradeReason = "none" | "files" | "attachments";

export type DraftSaveResult =
  | { status: "saved"; updatedAt: number }
  | { status: "deleted" }
  | { status: "superseded" }
  | { status: "degraded"; reason: Exclude<DraftDegradeReason, "none">; updatedAt: number }
  | { status: "failed"; reason: "quota" | "unavailable" };

export type DraftSaveOptions = {
  /** 调用方确认仅修改了正文（images/files/pastes 引用未变），走轻量路径跳过附件库写入。 */
  textOnly?: boolean;
};

/** 底层双库存储抽象：生产环境由 IndexedDbDraftBackend 实现，单元测试可注入内存后端。 */
export interface DraftKvBackend {
  /** 仅扫描轻量 `drafts` 对象库，不触碰 `draft_attachments`。 */
  listLite(): Promise<StoredDraftLiteRecord[]>;
  /** 读取单条轻量草稿记录（不含附件载荷）。 */
  getLite(key: string): Promise<StoredDraftLiteRecord | undefined>;
  /** 按所属草稿键读取关联附件载荷。 */
  getAttachments(draftKey: string): Promise<StoredAttachmentRecord[]>;
  /**
   * 写入轻量草稿记录，并在同一事务内可选执行附件增量变更与被淘汰草稿的级联删除。
   * 纯文本更新时 `attachments` 与 `deleteDraftKeys` 均为空，仅打开 `drafts` 对象库。
   */
  putLite(record: StoredDraftLiteRecord, options?: DraftPutLiteOptions): Promise<void>;
  /** 在同一事务内删除指定草稿并级联删除其全部关联附件。 */
  remove(keys: readonly string[]): Promise<void>;
}

type AttachmentPayloadRef =
  | { kind: "image"; source?: ImageSource; sketch?: SketchDocument }
  | { kind: "file"; blob: Blob };

type IndexMeta = {
  bytes: number;
  updatedAt: number;
  expiresAt: number;
  images: StoredImageManifest[];
  files: StoredFileManifest[];
  attachmentBytes: number;
  attachmentKeys: Set<string>;
  /** 最近一次读写已知的附件载荷引用，用于离散附件变更时跳过未改动附件的覆写。 */
  attachmentRefs?: Map<string, AttachmentPayloadRef>;
};

export type DraftStorageOptions = {
  ttlMs?: number;
  askTtlMs?: number;
  maxCount?: number;
  maxTotalBytes?: number;
  maxSingleBytes?: number;
  now?: () => number;
};

export function makeAttachmentKey(draftKey: string, kind: "image" | "file", id: string): string {
  return `${draftKey}\0${kind}\0${id}`;
}

/** O(1) 空草稿快速判定（供按键订阅热路径使用，避免同步文件遍历与正则扫描）。 */
export function isDraftLikelyEmpty(draft: Draft | undefined): boolean {
  if (!draft) return true;
  return draft.text.length === 0 && draft.images.length === 0 && draft.files.length === 0;
}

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

function normalizeStoredBlob(blob: unknown, name: string): File | undefined {
  if (typeof Blob === "undefined" || !(blob instanceof Blob)) return undefined;
  return typeof File !== "undefined" && !(blob instanceof File)
    ? new File([blob], name, { type: blob.type })
    : (blob as File);
}

function normalizePastes(rawPastes: unknown, text: string): TextPaste[] | undefined {
  const pastes = Array.isArray(rawPastes)
    ? rawPastes.filter(
        (item): item is TextPaste =>
          isObjectRecord(item) &&
          typeof item.id === "string" &&
          typeof item.content === "string" &&
          typeof item.lines === "number" &&
          typeof item.characters === "number" &&
          typeof item.preview === "string",
      )
    : undefined;
  return activePastesForText(text, pastes);
}

/** 将 v1 单表或通用草稿对象归一化回内存结构，防御损坏记录与 Blob/File 形态差异。 */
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
      const blob = !path ? normalizeStoredBlob(item.blob, item.name) : undefined;
      if (!path && !blob) continue;
      files.push(
        path
          ? { id: item.id, name: item.name, size, path }
          : { id: item.id, name: item.name, size, blob },
      );
    }
  }
  const activePastes = normalizePastes(raw.pastes, text);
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

/** 将 v2 轻量草稿记录与附件载荷拼装回内存 Draft 结构。 */
export function restoreDraftFromLite(
  lite: unknown,
  attachments: readonly StoredAttachmentRecord[],
): Draft | null {
  if (!isObjectRecord(lite)) return null;
  // 兼容极端情况下残留的 v1 记录形态。
  if (isObjectRecord(lite.draft) && typeof lite.text !== "string") {
    return restoreDraftFromStorage(lite.draft);
  }
  const text = typeof lite.text === "string" ? lite.text : "";
  const attachmentByKey = new Map<string, StoredAttachmentRecord>();
  for (const item of attachments) {
    if (isObjectRecord(item) && typeof item.attachmentKey === "string") {
      attachmentByKey.set(item.attachmentKey, item);
    }
  }

  const images: Attachment[] = [];
  if (Array.isArray(lite.images)) {
    for (const manifest of lite.images) {
      if (
        !isObjectRecord(manifest) ||
        typeof manifest.id !== "string" ||
        typeof manifest.name !== "string"
      ) {
        continue;
      }
      const attKey =
        typeof manifest.attachmentKey === "string" ? manifest.attachmentKey : undefined;
      const payload = attKey ? attachmentByKey.get(attKey) : undefined;
      let source: ImageSource | undefined;
      if (payload?.kind === "image" && isObjectRecord(payload.source)) {
        source = payload.source;
      } else if (typeof manifest.sourceUrl === "string" && manifest.sourceUrl.length > 0) {
        source = { Url: manifest.sourceUrl };
      }
      if (!source) continue;
      const image: Attachment = { id: manifest.id, name: manifest.name, source };
      if (isObjectRecord(manifest.comment)) {
        image.comment = manifest.comment as ImageComment;
      }
      if (payload?.kind === "image" && isObjectRecord(payload.sketch)) {
        image.sketch = payload.sketch;
      }
      if (typeof manifest.sketchUri === "string" && manifest.sketchUri.length > 0) {
        image.sketchUri = manifest.sketchUri;
      }
      images.push(image);
    }
  }

  const files: ComposerFile[] = [];
  if (Array.isArray(lite.files)) {
    for (const manifest of lite.files) {
      if (
        !isObjectRecord(manifest) ||
        typeof manifest.id !== "string" ||
        typeof manifest.name !== "string"
      ) {
        continue;
      }
      const size =
        typeof manifest.size === "number" && Number.isFinite(manifest.size) ? manifest.size : 0;
      const path =
        typeof manifest.path === "string" && manifest.path.length > 0 ? manifest.path : undefined;
      if (path) {
        files.push({ id: manifest.id, name: manifest.name, size, path });
        continue;
      }
      const attKey =
        typeof manifest.attachmentKey === "string" ? manifest.attachmentKey : undefined;
      const payload = attKey ? attachmentByKey.get(attKey) : undefined;
      const blob =
        payload?.kind === "file" ? normalizeStoredBlob(payload.blob, manifest.name) : undefined;
      if (!blob) continue;
      files.push({ id: manifest.id, name: manifest.name, size, blob });
    }
  }

  const activePastes = normalizePastes(lite.pastes, text);
  if (text.length === 0 && images.length === 0 && files.length === 0) return null;
  const prompt =
    isObjectRecord(lite.prompt) && Array.isArray(lite.prompt.order)
      ? {
          order: lite.prompt.order,
          mode: lite.prompt.mode === "ask" ? ("ask" as const) : undefined,
        }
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

function estimateTextAndPastesBytes(
  text: string,
  pastes: readonly TextPaste[] | undefined,
): number {
  let bytes = 64 + text.length * 2;
  if (pastes) {
    for (const paste of pastes) {
      bytes += 128 + paste.content.length * 2 + paste.preview.length * 2;
    }
  }
  return bytes;
}

/** 线性估算草稿存储体积（零 JSON.stringify 分配，避免大 Base64/File 造成主线程卡顿）。 */
export function estimateDraftBytes(draft: Draft): number {
  let bytes = estimateTextAndPastesBytes(draft.text, draft.pastes);
  for (const image of draft.images) bytes += estimateImageBytes(image);
  for (const file of draft.files) bytes += estimateFileBytes(file);
  return bytes;
}

/** 将完整内存 Draft 拆分为轻量 `drafts` 记录与独立 `draft_attachments` 载荷列表。 */
export function splitDraftToLiteAndAttachments(
  key: string,
  draft: Draft,
  bytes: number,
  updatedAt: number,
  expiresAt: number,
  revision?: string,
): {
  lite: StoredDraftLiteRecord;
  attachments: StoredAttachmentRecord[];
  attachmentBytes: number;
  attachmentRefs: Map<string, AttachmentPayloadRef>;
} {
  const images: StoredImageManifest[] = [];
  const files: StoredFileManifest[] = [];
  const attachments: StoredAttachmentRecord[] = [];
  const attachmentRefs = new Map<string, AttachmentPayloadRef>();
  let attachmentBytes = 0;

  for (const image of draft.images) {
    const imgBytes = estimateImageBytes(image);
    attachmentBytes += imgBytes;
    const isUrl = "Url" in image.source;
    const needsAttachmentStore = !isUrl || Boolean(image.sketch);
    const attachmentKey = needsAttachmentStore
      ? makeAttachmentKey(key, "image", image.id)
      : undefined;

    const manifest: StoredImageManifest = {
      id: image.id,
      name: image.name,
      bytes: imgBytes,
      ...("Url" in image.source ? { sourceUrl: image.source.Url } : {}),
      ...(attachmentKey ? { attachmentKey } : {}),
      ...(image.comment ? { comment: image.comment } : {}),
      ...(image.sketchUri ? { sketchUri: image.sketchUri } : {}),
    };
    images.push(manifest);

    if (attachmentKey) {
      const source = !isUrl ? image.source : undefined;
      attachments.push({
        attachmentKey,
        draftKey: key,
        kind: "image",
        id: image.id,
        ...(source ? { source } : {}),
        ...(image.sketch ? { sketch: image.sketch } : {}),
      });
      attachmentRefs.set(attachmentKey, {
        kind: "image",
        source,
        sketch: image.sketch,
      });
    }
  }

  for (const file of draft.files) {
    const fileBytes = estimateFileBytes(file);
    attachmentBytes += fileBytes;
    const hasBlob = !file.path && Boolean(file.blob);
    const attachmentKey = hasBlob ? makeAttachmentKey(key, "file", file.id) : undefined;

    const manifest: StoredFileManifest = {
      id: file.id,
      name: file.name,
      size: file.size,
      bytes: fileBytes,
      ...(file.path ? { path: file.path } : {}),
      ...(attachmentKey ? { attachmentKey } : {}),
    };
    files.push(manifest);

    if (attachmentKey && file.blob) {
      attachments.push({
        attachmentKey,
        draftKey: key,
        kind: "file",
        id: file.id,
        blob: file.blob,
      });
      attachmentRefs.set(attachmentKey, {
        kind: "file",
        blob: file.blob,
      });
    }
  }

  const lite: StoredDraftLiteRecord = {
    key,
    ...(revision ? { revision } : {}),
    text: draft.text,
    ...(draft.pastes && draft.pastes.length > 0 ? { pastes: draft.pastes } : {}),
    ...(draft.prompt ? { prompt: draft.prompt } : {}),
    images,
    files,
    bytes,
    updatedAt,
    expiresAt,
  };

  return { lite, attachments, attachmentBytes, attachmentRefs };
}

function isLegacyV1Record(raw: unknown): raw is StoredDraftRecord {
  return (
    isObjectRecord(raw) &&
    typeof raw.key === "string" &&
    isObjectRecord(raw.draft) &&
    typeof raw.text !== "string"
  );
}

/** 将 v1/旧版单表记录无损转换为轻量记录 + 附件载荷集合；损坏/空记录返回 null。 */
export function splitLegacyV1Record(raw: unknown): {
  lite: StoredDraftLiteRecord;
  attachments: StoredAttachmentRecord[];
} | null {
  if (!isLegacyV1Record(raw)) return null;
  const restored = restoreDraftFromStorage(raw.draft);
  if (!restored) return null;
  const updatedAt = typeof raw.updatedAt === "number" ? raw.updatedAt : 0;
  const expiresAt = typeof raw.expiresAt === "number" ? raw.expiresAt : 0;
  const bytes =
    typeof raw.bytes === "number" && Number.isFinite(raw.bytes) && raw.bytes > 0
      ? raw.bytes
      : estimateDraftBytes(restored);
  const revision = typeof raw.revision === "string" ? raw.revision : undefined;
  const { lite, attachments } = splitDraftToLiteAndAttachments(
    raw.key,
    restored,
    bytes,
    updatedAt,
    expiresAt,
    revision,
  );
  return { lite, attachments };
}

function isLiteRecordLikelyEmpty(lite: StoredDraftLiteRecord): boolean {
  return lite.text.length === 0 && lite.images.length === 0 && lite.files.length === 0;
}

function liteHasAttachmentKeys(lite: StoredDraftLiteRecord): boolean {
  for (const image of lite.images) {
    if (image.attachmentKey) return true;
  }
  for (const file of lite.files) {
    if (file.attachmentKey) return true;
  }
  return false;
}

function collectAttachmentKeys(
  images: readonly StoredImageManifest[],
  files: readonly StoredFileManifest[],
): Set<string> {
  const keys = new Set<string>();
  for (const image of images) {
    if (image.attachmentKey) keys.add(image.attachmentKey);
  }
  for (const file of files) {
    if (file.attachmentKey) keys.add(file.attachmentKey);
  }
  return keys;
}

function sumManifestAttachmentBytes(
  images: readonly StoredImageManifest[],
  files: readonly StoredFileManifest[],
): number {
  let total = 0;
  for (const image of images) {
    if (typeof image.bytes === "number" && Number.isFinite(image.bytes)) {
      total += image.bytes;
    }
  }
  for (const file of files) {
    if (typeof file.bytes === "number" && Number.isFinite(file.bytes)) {
      total += file.bytes;
    }
  }
  return total;
}

function sameAttachmentPayloadRef(
  prev: AttachmentPayloadRef | undefined,
  next: StoredAttachmentRecord,
): boolean {
  if (!prev || prev.kind !== next.kind) return false;
  if (prev.kind === "image" && next.kind === "image") {
    return prev.source === next.source && prev.sketch === next.sketch;
  }
  if (prev.kind === "file" && next.kind === "file") {
    return prev.blob === next.blob;
  }
  return false;
}

function manifestsMatchDraft(meta: IndexMeta, draft: Draft): boolean {
  if (meta.images.length !== draft.images.length || meta.files.length !== draft.files.length) {
    return false;
  }
  for (let i = 0; i < draft.images.length; i += 1) {
    const manifest = meta.images[i];
    const image = draft.images[i];
    if (manifest.id !== image.id || manifest.name !== image.name) return false;
  }
  for (let i = 0; i < draft.files.length; i += 1) {
    const manifest = meta.files[i];
    const file = draft.files[i];
    if (manifest.id !== file.id || manifest.path !== file.path) return false;
  }
  return true;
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

async function deleteAttachmentsForDraft(
  attachmentsStore: IDBObjectStore,
  draftKey: string,
): Promise<void> {
  const index = attachmentsStore.index(DRAFT_KEY_INDEX);
  const keys = await requestToPromise(index.getAllKeys(draftKey));
  for (const key of keys) {
    attachmentsStore.delete(key);
  }
}

/** 浏览器原生 IndexedDB v2 双对象库存储后端。 */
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
      request.onupgradeneeded = (event) => {
        const db = request.result;
        const oldVersion = typeof event?.oldVersion === "number" ? event.oldVersion : 0;

        if (!db.objectStoreNames.contains(REQUESTS_STORE_NAME)) {
          const marks = db.createObjectStore(REQUESTS_STORE_NAME, { keyPath: "requestId" });
          marks.createIndex("session", ["scope", "sessionId"]);
        }
        if (!db.objectStoreNames.contains(DRAFTS_STORE_NAME)) {
          const store = db.createObjectStore(DRAFTS_STORE_NAME, { keyPath: "key" });
          store.createIndex(UPDATED_AT_INDEX, "updatedAt", { unique: false });
        }
        if (!db.objectStoreNames.contains(ATTACHMENTS_STORE_NAME)) {
          const attachmentsStore = db.createObjectStore(ATTACHMENTS_STORE_NAME, {
            keyPath: "attachmentKey",
          });
          attachmentsStore.createIndex(DRAFT_KEY_INDEX, "draftKey", { unique: false });
        }

        // v1/v2 -> v3 原地无损迁移：逐条将单表草稿的大体积附件迁入 draft_attachments，保留 #1..#k 顺序。
        const tx = request.transaction;
        if (oldVersion > 0 && oldVersion < DB_VERSION && tx) {
          const draftsStore = tx.objectStore(DRAFTS_STORE_NAME);
          const attachmentsStore = tx.objectStore(ATTACHMENTS_STORE_NAME);
          const cursorReq = draftsStore.openCursor();
          cursorReq.onsuccess = () => {
            const cursor = cursorReq.result;
            if (!cursor) return;
            if (isLegacyV1Record(cursor.value)) {
              const migrated = splitLegacyV1Record(cursor.value);
              if (!migrated) {
                cursor.delete();
              } else {
                for (const attachment of migrated.attachments) {
                  attachmentsStore.put(attachment);
                }
                cursor.update(migrated.lite);
              }
            }
            cursor.continue();
          };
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
    storeNames: readonly string[],
    mode: IDBTransactionMode,
    executor: (tx: IDBTransaction) => Promise<T>,
  ): Promise<T> {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      const db = await this.open();
      try {
        return await this.runTransaction(db, storeNames, mode, executor);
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
    storeNames: readonly string[],
    mode: IDBTransactionMode,
    executor: (tx: IDBTransaction) => Promise<T>,
  ): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const scope = storeNames.length === 1 ? storeNames[0] : [...storeNames];
      const tx = db.transaction(scope, mode);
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

      void executor(tx).then(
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

  markers(scope: string, sessionId: string): Promise<QueueMarker[]> {
    return this.run([REQUESTS_STORE_NAME], "readonly", (tx) =>
      requestToPromise(
        tx.objectStore(REQUESTS_STORE_NAME).index("session").getAll([scope, sessionId]),
      ),
    );
  }

  /** 待核对副本不参加普通草稿的 TTL、降级或淘汰。仅移走正在提交的那一版。 */
  stage(marker: QueueMarker): Promise<void> {
    return this.run(
      [DRAFTS_STORE_NAME, ATTACHMENTS_STORE_NAME, REQUESTS_STORE_NAME],
      "readwrite",
      async (tx) => {
        const draftsStore = tx.objectStore(DRAFTS_STORE_NAME);
        const attachmentsStore = tx.objectStore(ATTACHMENTS_STORE_NAME);
        const marks = tx.objectStore(REQUESTS_STORE_NAME);
        marks.add(marker);
        if (!marker.revision) return;
        const current: StoredDraftLiteRecord | undefined = await requestToPromise(
          draftsStore.get(marker.sessionId),
        );
        // 即使另一标签页的防抖写入晚于回执，也不能复活已提交的修订。
        // 仅保留最近 256 个修订号；不写正文，也不加入待核对索引。
        const requestId = `retired:${marker.sessionId}`;
        const retired: { revisions: string[] } | undefined = await requestToPromise(
          marks.get(requestId),
        );
        const retiredRevisions = [...(retired?.revisions ?? []), marker.revision];
        if (marker.previousRevision) retiredRevisions.push(marker.previousRevision);
        marks.put({ requestId, revisions: retiredRevisions.slice(-256) });
        if (current?.revision && retiredRevisions.includes(current.revision)) {
          draftsStore.delete(marker.sessionId);
          await deleteAttachmentsForDraft(attachmentsStore, marker.sessionId);
        }
      },
    );
  }

  /** 撤回/拒绝的副本与回执一起结算。有新输入时保留为独立取回稿。 */
  settle(
    marker: QueueMarker,
    recover: boolean,
    editorEmpty: boolean,
  ): Promise<"done" | "installed" | "separate"> {
    return this.run(
      [DRAFTS_STORE_NAME, ATTACHMENTS_STORE_NAME, REQUESTS_STORE_NAME],
      "readwrite",
      async (tx) => {
        const draftsStore = tx.objectStore(DRAFTS_STORE_NAME);
        const attachmentsStore = tx.objectStore(ATTACHMENTS_STORE_NAME);
        const marks = tx.objectStore(REQUESTS_STORE_NAME);
        if (!(await requestToPromise(marks.getKey(marker.requestId)))) return "done";
        const draft = marker.draft;
        if (recover && draft) {
          if (!editorEmpty || (await requestToPromise(draftsStore.getKey(marker.sessionId)))) {
            marks.put({ ...marker, recovered: true });
            return "separate";
          }
          const now = Date.now();
          const { lite, attachments } = splitDraftToLiteAndAttachments(
            marker.sessionId,
            draft,
            estimateDraftBytes(draft),
            now,
            now + DRAFT_TTL_MS,
            draftRevision(draft),
          );
          for (const att of attachments) {
            attachmentsStore.put(att);
          }
          draftsStore.put(lite);
        }
        marks.delete(marker.requestId);
        return recover && draft ? "installed" : "done";
      },
    );
  }

  listLite(): Promise<StoredDraftLiteRecord[]> {
    return this.run([DRAFTS_STORE_NAME], "readonly", (tx) => {
      const store = tx.objectStore(DRAFTS_STORE_NAME);
      return requestToPromise(store.getAll()) as Promise<StoredDraftLiteRecord[]>;
    });
  }

  getLite(key: string): Promise<StoredDraftLiteRecord | undefined> {
    return this.run([DRAFTS_STORE_NAME], "readonly", (tx) => {
      const store = tx.objectStore(DRAFTS_STORE_NAME);
      return requestToPromise(store.get(key)) as Promise<StoredDraftLiteRecord | undefined>;
    });
  }

  getAttachments(draftKey: string): Promise<StoredAttachmentRecord[]> {
    return this.run([ATTACHMENTS_STORE_NAME], "readonly", (tx) => {
      const store = tx.objectStore(ATTACHMENTS_STORE_NAME);
      const index = store.index(DRAFT_KEY_INDEX);
      return requestToPromise(index.getAll(draftKey)) as Promise<StoredAttachmentRecord[]>;
    });
  }

  putLite(record: StoredDraftLiteRecord, options?: DraftPutLiteOptions): Promise<void> {
    const putAttachments = options?.attachments?.put ?? [];
    const deleteAttachmentKeys = options?.attachments?.deleteKeys ?? [];
    const deleteDraftKeys = options?.deleteDraftKeys ?? [];
    const needsAttachmentsStore =
      putAttachments.length > 0 || deleteAttachmentKeys.length > 0 || deleteDraftKeys.length > 0;
    const checkRetired = Boolean(record.revision);

    const stores: string[] = [DRAFTS_STORE_NAME];
    if (needsAttachmentsStore) stores.push(ATTACHMENTS_STORE_NAME);
    if (checkRetired) stores.push(REQUESTS_STORE_NAME);

    return this.run(stores, "readwrite", async (tx) => {
      if (record.revision) {
        const retired: { revisions?: string[] } | undefined = await requestToPromise(
          tx.objectStore(REQUESTS_STORE_NAME).get(`retired:${record.key}`),
        );
        if (retired?.revisions?.includes(record.revision)) return;
      }

      const draftsStore = tx.objectStore(DRAFTS_STORE_NAME);
      if (needsAttachmentsStore) {
        const attachmentsStore = tx.objectStore(ATTACHMENTS_STORE_NAME);
        for (const delKey of deleteDraftKeys) {
          draftsStore.delete(delKey);
          await deleteAttachmentsForDraft(attachmentsStore, delKey);
        }
        for (const attKey of deleteAttachmentKeys) {
          attachmentsStore.delete(attKey);
        }
        for (const att of putAttachments) {
          attachmentsStore.put(att);
        }
      }
      await requestToPromise(draftsStore.put(record));
    });
  }

  remove(keys: readonly string[]): Promise<void> {
    if (keys.length === 0) return Promise.resolve();
    return this.run([DRAFTS_STORE_NAME, ATTACHMENTS_STORE_NAME], "readwrite", async (tx) => {
      const draftsStore = tx.objectStore(DRAFTS_STORE_NAME);
      const attachmentsStore = tx.objectStore(ATTACHMENTS_STORE_NAME);
      for (const key of keys) {
        draftsStore.delete(key);
        await deleteAttachmentsForDraft(attachmentsStore, key);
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
 * - 维护轻量内存目录索引，启动与配额回收仅扫描 drafts 对象库，绝不反序列化闲置附件；
 * - 区分纯文本轻量更新与离散附件差异写入，消除持续打字时的附件写放大；
 * - 统一管理 TTL 过期、条数/字节数滚动淘汰与 QuotaExceededError 自愈，级联清理孤儿附件。
 */
export class DraftStorage {
  private readonly backend: DraftKvBackend;
  private readonly ttlMs: number;
  private readonly askTtlMs: number;
  private readonly maxCount: number;
  private readonly maxTotalBytes: number;
  private readonly maxSingleBytes: number;
  private readonly now: () => number;

  /** 内存轻量目录镜像：记录已知持久化草稿的元数据与附件清单，用于 O(N log N) 淘汰与差异写。 */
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

  private buildMetaFromLite(
    record: StoredDraftLiteRecord,
    attachmentRefs?: Map<string, AttachmentPayloadRef>,
  ): IndexMeta {
    const images = Array.isArray(record.images) ? record.images : [];
    const files = Array.isArray(record.files) ? record.files : [];
    const updatedAt = typeof record.updatedAt === "number" ? record.updatedAt : 0;
    const expiresAt = typeof record.expiresAt === "number" ? record.expiresAt : 0;
    const bytes =
      typeof record.bytes === "number" && Number.isFinite(record.bytes) ? record.bytes : 0;
    return {
      bytes,
      updatedAt,
      expiresAt,
      images,
      files,
      attachmentBytes: sumManifestAttachmentBytes(images, files),
      attachmentKeys: collectAttachmentKeys(images, files),
      attachmentRefs,
    };
  }

  private syncIndexFromLiteRecords(records: readonly StoredDraftLiteRecord[]): void {
    const prevRefs = new Map<string, Map<string, AttachmentPayloadRef> | undefined>();
    for (const [key, meta] of this.index.entries()) {
      prevRefs.set(key, meta.attachmentRefs);
    }
    this.index.clear();
    for (const record of records) {
      if (!isObjectRecord(record) || typeof record.key !== "string") continue;
      this.index.set(record.key, this.buildMetaFromLite(record, prevRefs.get(record.key)));
    }
    this.indexLoaded = true;
  }

  private async ensureIndexLoaded(): Promise<void> {
    if (this.indexLoaded) return;
    const records = await this.backend.listLite();
    this.syncIndexFromLiteRecords(records);
  }

  /** 判断某草稿键当前是否存在于轻量目录中（需在 loadCatalog 完成后使用）。 */
  hasInIndex(key: string): boolean {
    return this.index.has(key);
  }

  /** 启动轻量目录加载：仅扫描 drafts 对象库，清扫过期/损坏/超预算草稿并级联清理附件。 */
  loadCatalog(): Promise<DraftCatalogEntry[]> {
    return this.enqueue(async () => {
      let rawRecords: StoredDraftLiteRecord[];
      try {
        rawRecords = await this.backend.listLite();
      } catch {
        return [];
      }
      const now = this.now();
      const valid: StoredDraftLiteRecord[] = [];
      const toDelete: string[] = [];

      for (const record of rawRecords) {
        if (!isObjectRecord(record) || typeof record.key !== "string") continue;
        const expiresAt = typeof record.expiresAt === "number" ? record.expiresAt : 0;
        if (expiresAt <= now) {
          toDelete.push(record.key);
          continue;
        }
        const text = typeof record.text === "string" ? record.text : "";
        const images = Array.isArray(record.images) ? record.images : [];
        const files = Array.isArray(record.files) ? record.files : [];
        const normalizedLite: StoredDraftLiteRecord = {
          key: record.key,
          text,
          ...(Array.isArray(record.pastes) && record.pastes.length > 0
            ? { pastes: record.pastes }
            : {}),
          images,
          files,
          bytes:
            typeof record.bytes === "number" && record.bytes > 0
              ? record.bytes
              : estimateTextAndPastesBytes(text, record.pastes) +
                sumManifestAttachmentBytes(images, files),
          updatedAt: typeof record.updatedAt === "number" ? record.updatedAt : now,
          expiresAt,
        };
        if (isLiteRecordLikelyEmpty(normalizedLite)) {
          toDelete.push(record.key);
          continue;
        }
        valid.push(normalizedLite);
      }

      // 按最近编辑时间降序保留最新一批，超条数或总预算的旧记录立即滚动淘汰。
      valid.sort((a, b) => b.updatedAt - a.updatedAt);
      const kept: StoredDraftLiteRecord[] = [];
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

      this.syncIndexFromLiteRecords(kept);
      if (toDelete.length > 0) {
        await this.backend.remove(toDelete).catch(() => undefined);
      }
      return kept.map((item) => ({
        key: item.key,
        bytes: item.bytes,
        updatedAt: item.updatedAt,
        expiresAt: item.expiresAt,
      }));
    });
  }

  /** 读取全部有效草稿（兼容显式全量读取接口；冷启动应改用 loadCatalog + loadOne）。 */
  loadAll(): Promise<StoredDraftRecord[]> {
    return this.enqueue(async () => {
      let rawRecords: StoredDraftLiteRecord[];
      try {
        rawRecords = await this.backend.listLite();
      } catch {
        return [];
      }
      const now = this.now();
      const valid: Array<{ lite: StoredDraftLiteRecord; record: StoredDraftRecord }> = [];
      const toDelete: string[] = [];

      for (const lite of rawRecords) {
        if (!isObjectRecord(lite) || typeof lite.key !== "string") continue;
        const expiresAt = typeof lite.expiresAt === "number" ? lite.expiresAt : 0;
        if (expiresAt <= now) {
          toDelete.push(lite.key);
          continue;
        }
        const attachments = liteHasAttachmentKeys(lite)
          ? await this.backend.getAttachments(lite.key)
          : [];
        const restored = restoreDraftFromLite(lite, attachments);
        if (!restored) {
          toDelete.push(lite.key);
          continue;
        }
        const updatedAt = typeof lite.updatedAt === "number" ? lite.updatedAt : now;
        const bytes =
          typeof lite.bytes === "number" && lite.bytes > 0
            ? lite.bytes
            : estimateDraftBytes(restored);
        if (lite.revision) revisions.set(restored, lite.revision);
        valid.push({
          lite,
          record: {
            key: lite.key,
            ...(lite.revision ? { revision: lite.revision } : {}),
            draft: restored,
            bytes,
            updatedAt,
            expiresAt,
          },
        });
      }

      valid.sort((a, b) => b.record.updatedAt - a.record.updatedAt);
      const keptLite: StoredDraftLiteRecord[] = [];
      const keptRecords: StoredDraftRecord[] = [];
      let totalBytes = 0;
      for (const item of valid) {
        const withinCount = keptRecords.length < this.maxCount;
        const withinBytes =
          keptRecords.length === 0 || totalBytes + item.record.bytes <= this.maxTotalBytes;
        if (withinCount && withinBytes) {
          keptLite.push(item.lite);
          keptRecords.push(item.record);
          totalBytes += item.record.bytes;
        } else {
          toDelete.push(item.record.key);
        }
      }

      this.syncIndexFromLiteRecords(keptLite);
      if (toDelete.length > 0) {
        await this.backend.remove(toDelete).catch(() => undefined);
      }
      return keptRecords;
    });
  }

  /** 按单键懒加载完整草稿（先读轻量清单，仅在包含外键附件时读取 draft_attachments）。 */
  loadOne(key: string): Promise<StoredDraftRecord | null> {
    return this.enqueue(async () => {
      try {
        const lite = await this.backend.getLite(key);
        if (!lite) {
          this.index.delete(key);
          return null;
        }
        const now = this.now();
        if (lite.expiresAt <= now) {
          this.index.delete(key);
          await this.backend.remove([key]).catch(() => undefined);
          return null;
        }
        const attachments = liteHasAttachmentKeys(lite)
          ? await this.backend.getAttachments(key)
          : [];
        const restored = restoreDraftFromLite(lite, attachments);
        if (!restored) {
          this.index.delete(key);
          await this.backend.remove([key]).catch(() => undefined);
          return null;
        }
        const bytes =
          typeof lite.bytes === "number" && lite.bytes > 0
            ? lite.bytes
            : estimateDraftBytes(restored);
        if (lite.revision) revisions.set(restored, lite.revision);
        const normalized: StoredDraftRecord = {
          key: lite.key,
          ...(lite.revision ? { revision: lite.revision } : {}),
          draft: restored,
          bytes,
          updatedAt: lite.updatedAt,
          expiresAt: lite.expiresAt,
        };

        // 缓存本次恢复出的附件载荷引用，后续纯文本/局部附件编辑可直接跳过未改动载荷写入。
        const attachmentRefs = new Map<string, AttachmentPayloadRef>();
        for (const image of restored.images) {
          const isUrl = "Url" in image.source;
          if (!isUrl || image.sketch) {
            attachmentRefs.set(makeAttachmentKey(key, "image", image.id), {
              kind: "image",
              source: !isUrl ? image.source : undefined,
              sketch: image.sketch,
            });
          }
        }
        for (const file of restored.files) {
          if (!file.path && file.blob) {
            attachmentRefs.set(makeAttachmentKey(key, "file", file.id), {
              kind: "file",
              blob: file.blob,
            });
          }
        }
        this.index.set(key, this.buildMetaFromLite({ ...lite, bytes }, attachmentRefs));
        return normalized;
      } catch {
        return null;
      }
    });
  }

  /** 保存草稿（空草稿自动转删除）；支持纯文本轻量路径与离散附件差异写入。 */
  save(
    key: string,
    draft: Draft | undefined,
    options: DraftSaveOptions = {},
  ): Promise<DraftSaveResult> {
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

      const updatedAt = this.now();
      const expiresAt = updatedAt + this.ttlForKey(key);
      const revision = draft ? draftRevision(draft) : undefined;
      const existingMeta = this.index.get(key);

      // 纯文本轻量快路径：仅更新 drafts 轻量记录，完全跳过 draft_attachments 序列化与写入。
      const hasNoAttachments = cleaned.images.length === 0 && cleaned.files.length === 0;
      const canUseTextOnlyFastPath =
        Boolean(options.textOnly) &&
        (hasNoAttachments ||
          (existingMeta !== undefined && manifestsMatchDraft(existingMeta, cleaned)));

      if (canUseTextOnlyFastPath) {
        const attachmentBytes = existingMeta?.attachmentBytes ?? 0;
        const totalBytes =
          estimateTextAndPastesBytes(cleaned.text, cleaned.pastes) + attachmentBytes;
        if (totalBytes <= this.maxSingleBytes || cleaned.prompt) {
          const lite: StoredDraftLiteRecord = {
            key,
            ...(revision ? { revision } : {}),
            text: cleaned.text,
            ...(cleaned.pastes && cleaned.pastes.length > 0 ? { pastes: cleaned.pastes } : {}),
            ...(cleaned.prompt ? { prompt: cleaned.prompt } : {}),
            images: existingMeta?.images ?? [],
            files: existingMeta?.files ?? [],
            bytes: totalBytes,
            updatedAt,
            expiresAt,
          };
          const evicted = this.planEvictions(key, totalBytes, updatedAt);
          try {
            await this.backend.putLite(
              lite,
              evicted.length > 0 ? { deleteDraftKeys: evicted } : undefined,
            );
            for (const oldKey of evicted) this.index.delete(oldKey);
            this.index.set(key, this.buildMetaFromLite(lite, existingMeta?.attachmentRefs));
            return { status: "saved", updatedAt };
          } catch (error) {
            if (!isQuotaExceededError(error)) {
              return { status: "failed", reason: "unavailable" };
            }
            return this.recoverFromQuota(
              key,
              cleaned,
              totalBytes,
              updatedAt,
              expiresAt,
              "none",
              true,
              revision,
            );
          }
        }
      }

      // 完整路径（离散附件变更 / 首次含附件保存 / 超单条预算降级）：按附件 ID 与载荷引用做差异写入。
      // 撤回的结构化提示必须整条可重发，不能退化为可能执行的命令或纯文字。
      const fitted = cleaned.prompt
        ? { draft: cleaned, bytes: estimateDraftBytes(cleaned), degraded: "none" as const }
        : fitDraftToBudget(cleaned, this.maxSingleBytes);
      if (!fitted) {
        await this.backend.remove([key]).catch(() => undefined);
        this.index.delete(key);
        return { status: "deleted" };
      }

      const { lite, attachments, attachmentRefs } = splitDraftToLiteAndAttachments(
        key,
        fitted.draft,
        fitted.bytes,
        updatedAt,
        expiresAt,
        revision,
      );

      const mutation = this.diffAttachments(existingMeta, attachments);
      const evicted = this.planEvictions(key, lite.bytes, updatedAt);
      const putOptions: DraftPutLiteOptions | undefined =
        mutation || evicted.length > 0
          ? {
              ...(mutation ? { attachments: mutation } : {}),
              ...(evicted.length > 0 ? { deleteDraftKeys: evicted } : {}),
            }
          : undefined;

      try {
        await this.backend.putLite(lite, putOptions);
        for (const oldKey of evicted) this.index.delete(oldKey);
        this.index.set(key, this.buildMetaFromLite(lite, attachmentRefs));
        return fitted.degraded === "none"
          ? { status: "saved", updatedAt }
          : { status: "degraded", reason: fitted.degraded, updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) {
          return { status: "failed", reason: "unavailable" };
        }
        return this.recoverFromQuota(
          key,
          fitted.draft,
          fitted.bytes,
          updatedAt,
          expiresAt,
          fitted.degraded,
          false,
          revision,
        );
      }
    });
  }

  private diffAttachments(
    existingMeta: IndexMeta | undefined,
    desired: readonly StoredAttachmentRecord[],
  ): DraftAttachmentMutation | undefined {
    const existingKeys = existingMeta?.attachmentKeys ?? new Set<string>();
    const prevRefs = existingMeta?.attachmentRefs;
    const desiredKeys = new Set<string>();
    const put: StoredAttachmentRecord[] = [];

    for (const att of desired) {
      desiredKeys.add(att.attachmentKey);
      const alreadyPersisted = existingKeys.has(att.attachmentKey);
      if (!alreadyPersisted || !sameAttachmentPayloadRef(prevRefs?.get(att.attachmentKey), att)) {
        put.push(att);
      }
    }

    const deleteKeys: string[] = [];
    for (const oldKey of existingKeys) {
      if (!desiredKeys.has(oldKey)) deleteKeys.push(oldKey);
    }

    if (put.length === 0 && deleteKeys.length === 0) return undefined;
    return {
      ...(put.length > 0 ? { put } : {}),
      ...(deleteKeys.length > 0 ? { deleteKeys } : {}),
    };
  }

  /**
   * 真实浏览器配额不足时的自愈流程（全程仅扫描轻量 drafts 对象库）：
   * 1. 重读轻量目录，清除全部已过期项（级联删附件）；
   * 2. 按最旧优先分批淘汰其余草稿并重试写入（O(log N) 轮）；
   * 3. 其余草稿全部清空仍放不下时，先删同 key 旧记录释放写时复制空间，再逐级瘦身死守正文。
   */
  private async recoverFromQuota(
    key: string,
    draft: Draft,
    bytes: number,
    updatedAt: number,
    expiresAt: number,
    initialDegraded: DraftDegradeReason,
    textOnly: boolean,
    revision?: string,
  ): Promise<DraftSaveResult> {
    let allLite: StoredDraftLiteRecord[];
    try {
      allLite = await this.backend.listLite();
      this.syncIndexFromLiteRecords(allLite);
    } catch {
      return { status: "failed", reason: "unavailable" };
    }

    const split = splitDraftToLiteAndAttachments(key, draft, bytes, updatedAt, expiresAt, revision);
    const existingMeta = this.index.get(key);
    const initialMutation = textOnly
      ? undefined
      : this.diffAttachments(existingMeta, split.attachments);

    const expiredKeys: string[] = [];
    const others: StoredDraftLiteRecord[] = [];
    for (const item of allLite) {
      if (item.key === key) continue;
      if (item.expiresAt <= updatedAt) expiredKeys.push(item.key);
      else others.push(item);
    }

    if (expiredKeys.length > 0) {
      try {
        await this.backend.putLite(split.lite, {
          ...(initialMutation ? { attachments: initialMutation } : {}),
          deleteDraftKeys: expiredKeys,
        });
        for (const oldKey of expiredKeys) this.index.delete(oldKey);
        this.index.set(key, this.buildMetaFromLite(split.lite, split.attachmentRefs));
        return initialDegraded === "none"
          ? { status: "saved", updatedAt }
          : { status: "degraded", reason: initialDegraded, updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) return { status: "failed", reason: "unavailable" };
        // 即使本次联合写失败，也先把过期记录单独级联删掉释放空间。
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
        await this.backend.putLite(
          split.lite,
          initialMutation ? { attachments: initialMutation } : undefined,
        );
        this.index.set(key, this.buildMetaFromLite(split.lite, split.attachmentRefs));
        return initialDegraded === "none"
          ? { status: "saved", updatedAt }
          : { status: "degraded", reason: initialDegraded, updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) return { status: "failed", reason: "unavailable" };
      }
    }

    // 若同 key 原本已有较大旧记录，先级联删除释放底层写时复制空间，再以全量附件重试一次。
    if (allLite.some((item) => item.key === key)) {
      await this.backend.remove([key]).catch(() => undefined);
      this.index.delete(key);
      try {
        await this.backend.putLite(
          split.lite,
          split.attachments.length > 0 ? { attachments: { put: split.attachments } } : undefined,
        );
        this.index.set(key, this.buildMetaFromLite(split.lite, split.attachmentRefs));
        return initialDegraded === "none"
          ? { status: "saved", updatedAt }
          : { status: "degraded", reason: initialDegraded, updatedAt };
      } catch (error) {
        if (!isQuotaExceededError(error)) return { status: "failed", reason: "unavailable" };
      }
    }

    // 其他草稿全清空仍报配额不足：当前草稿自身超配额，逐级裁剪并保底保存正文。
    if (draft.prompt) return { status: "failed", reason: "quota" };
    for (const candidate of buildQuotaFallbackCandidates(draft)) {
      const candidateBytes = estimateDraftBytes(candidate.draft);
      const shrunk = splitDraftToLiteAndAttachments(
        key,
        candidate.draft,
        candidateBytes,
        updatedAt,
        expiresAt,
        revision,
      );
      try {
        await this.backend.putLite(
          shrunk.lite,
          shrunk.attachments.length > 0 ? { attachments: { put: shrunk.attachments } } : undefined,
        );
        this.index.set(key, this.buildMetaFromLite(shrunk.lite, shrunk.attachmentRefs));
        return {
          status: "degraded",
          reason: initialDegraded === "attachments" ? "attachments" : candidate.reason,
          updatedAt,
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

  /** 删除指定草稿键（级联清理关联附件）。 */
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

  /** 清扫已过期的草稿，返回被清理的键列表（仅扫描轻量 drafts，级联清理附件）。 */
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
