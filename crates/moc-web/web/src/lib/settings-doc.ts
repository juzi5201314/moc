// 设置文档的纯函数：按 path 段读写 document、字段文本 ↔ 值的转换。
// 解析规则对齐 moc-tui `settings/forms.rs` 的 `parse`（数值支持 k/m 与千分位）。

import { t } from "@/lib/i18n";
import type { ConfigField, ConfigScope, FieldKind, SettingsDocument } from "@/protocol/types";

type Json = Record<string, unknown>;

function isObject(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function getPath(root: unknown, path: string[]): unknown {
  let current: unknown = root;
  for (const segment of path) {
    if (!isObject(current)) return undefined;
    current = current[segment];
  }
  return current;
}

/** 返回新对象：`value === undefined` 时删除该键，并清掉因此变空的父对象。 */
export function setPath(root: Json, path: string[], value: unknown): Json {
  // 空表也声明了一个模型或通配规则，重置最后一项时只清理模型内部的空对象。
  if (value === undefined) {
    const depth =
      path[0] === "providers" && path[2] === "models"
        ? 4
        : path[0] === "defaults" && path[1] === "models"
          ? 3
          : 0;
    if (depth && path.length > depth) {
      const prefix = path.slice(0, depth);
      const model = getPath(root, prefix);
      if (isObject(model)) return setPath(root, prefix, setPath(model, path.slice(depth), value));
    }
  }
  const [head, ...rest] = path;
  if (head === undefined) return root;
  const next: Json = { ...root };
  if (rest.length === 0) {
    if (value === undefined) delete next[head];
    else next[head] = value;
    return next;
  }
  const child = isObject(next[head]) ? (next[head] as Json) : {};
  const updated = setPath(child, rest, value);
  if (Object.keys(updated).length === 0 && value === undefined) delete next[head];
  else next[head] = updated;
  return next;
}

/** 值 → 输入框文本。 */
export function formatField(value: unknown, kind: FieldKind): string {
  if (value === undefined || value === null) return "";
  // 数组形态的 choice（模型 `input`）按选项值的 "a, b" 写法展示。
  if (kind.type === "choice" && Array.isArray(value)) return value.join(", ");
  if (kind.type === "strings") {
    return Array.isArray(value) ? value.filter((item) => typeof item === "string").join(", ") : "";
  }
  if (kind.type === "object" || kind.type === "json") return JSON.stringify(value, null, 2);
  return typeof value === "string" ? value : JSON.stringify(value);
}

export type ParseResult = { ok: true; value: unknown } | { ok: false; error: string };

function parseScaled(text: string): { base: string; multiplier: number } {
  const plain = text.replaceAll(",", "").trim();
  const last = plain.at(-1)?.toLowerCase();
  if (last === "k") return { base: plain.slice(0, -1).trim(), multiplier: 1_000 };
  if (last === "m") return { base: plain.slice(0, -1).trim(), multiplier: 1_000_000 };
  return { base: plain, multiplier: 1 };
}

/** 输入框文本 → 值；空文本返回 `undefined`（删除该键，回落到继承值）。 */
export function parseField(text: string, kind: FieldKind): ParseResult {
  const trimmed = text.trim();
  if (!trimmed) return { ok: true, value: undefined };
  switch (kind.type) {
    case "bool":
    case "optional_bool":
      return { ok: true, value: trimmed === "true" };
    case "signed_integer":
    case "integer": {
      const { base, multiplier } = parseScaled(trimmed);
      if (!(kind.type === "signed_integer" ? /^-?\d+$/ : /^\d+$/).test(base))
        return { ok: false, error: t("set.err_int") };
      const value = Number(base) * multiplier;
      if (!Number.isSafeInteger(value)) return { ok: false, error: t("set.err_range") };
      return { ok: true, value };
    }
    case "signed_number":
    case "number": {
      const { base, multiplier } = parseScaled(trimmed);
      const value = Number(base) * multiplier;
      if (!base || !Number.isFinite(value) || (kind.type === "number" && value < 0)) {
        return {
          ok: false,
          error: t(kind.type === "number" ? "set.err_nonneg" : "set.err_num"),
        };
      }
      return { ok: true, value };
    }
    case "strings":
      return {
        ok: true,
        value: trimmed
          .split(",")
          .map((item) => item.trim())
          .filter(Boolean),
      };
    case "object":
    case "json":
      try {
        const value: unknown = JSON.parse(trimmed);
        if (
          kind.type === "object" ? !isObject(value) && typeof value !== "string" : value === null
        ) {
          return {
            ok: false,
            error: t(kind.type === "object" ? "set.err_obj" : "set.err_null"),
          };
        }
        return { ok: true, value };
      } catch (error) {
        return { ok: false, error: t("set.err_json", { error: String(error) }) };
      }
    default:
      return { ok: true, value: text };
  }
}

/** Choice 选项展示：标签与取值相同时只显示一次（同 `ChoiceOption::display`）。 */
export function choiceDisplay(option: { value: string; label: string }): string {
  return option.label === option.value ? option.value : `${option.label} (${option.value})`;
}

/** 面向现代 UI 下拉与分段器的精炼展示标签：优先使用可读 label，避免冗余括号堆叠。 */
export function choiceLabel(option: { value: string; label: string }): string {
  return option.label || option.value;
}

/** 判断两个 JSON 值是否语义相等，用于精准判定某字段是否真正覆写了默认值。 */
export function valuesEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (a === null || b === null || typeof a !== typeof b) return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    return a.every((item, idx) => valuesEqual(item, b[idx]));
  }
  if (isObject(a) && isObject(b)) {
    const aKeys = Object.keys(a);
    const bKeys = Object.keys(b);
    if (aKeys.length !== bKeys.length) return false;
    return aKeys.every((key) => key in b && valuesEqual(a[key], b[key]));
  }
  return false;
}

/** 判断配置路径是否为字节数上限/配额类字段，供 ByteSizeEditor 提供 KiB/MiB/GiB 回显与缩写解析。 */
export function isByteField(path: string[]): boolean {
  const leaf = path.at(-1);
  if (!leaf) return false;
  return leaf.endsWith("_bytes") || leaf === "bytes";
}

/** 将字节数格式化为人类易读的二进制单位（如 `50 MiB`、`8 GiB`、`256 KiB`）。 */
export function formatBytesHuman(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes === 0) return "0 B";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"] as const;
  let value = bytes;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  const formatted = Number.isInteger(value)
    ? String(value)
    : value >= 100
      ? value.toFixed(0)
      : value >= 10
        ? value.toFixed(1).replace(/\.0$/, "")
        : value.toFixed(2).replace(/\.?0+$/, "");
  return `${formatted} ${units[idx]}`;
}

/** 解析字节输入：支持纯整数或二进制/十进制缩写（如 `8g`、`512 MiB`、`256k`、`4096`）。 */
export function parseByteSize(text: string): ParseResult {
  const trimmed = text.trim();
  if (!trimmed) return { ok: true, value: undefined };
  const plain = trimmed.replaceAll(",", "").replaceAll("_", "");
  const match = /^(\d+(?:\.\d+)?)\s*(b|k|kb|kib|m|mb|mib|g|gb|gib|t|tb|tib)?$/i.exec(plain);
  if (!match) return { ok: false, error: t("set.err_int") };
  const num = Number(match[1]);
  const unit = (match[2] ?? "").toLowerCase();
  const mult: Record<string, number> = {
    "": 1,
    b: 1,
    k: 1024,
    kb: 1024,
    kib: 1024,
    m: 1024 ** 2,
    mb: 1024 ** 2,
    mib: 1024 ** 2,
    g: 1024 ** 3,
    gb: 1024 ** 3,
    gib: 1024 ** 3,
    t: 1024 ** 4,
    tb: 1024 ** 4,
    tib: 1024 ** 4,
  };
  const value = Math.round(num * (mult[unit] ?? 1));
  if (!Number.isSafeInteger(value) || value < 0) return { ok: false, error: t("set.err_range") };
  return { ok: true, value };
}

// ---------- 模型 / 供应商 ID 重命名与角色/Fusion 引用同步（对齐 moc-tui） ----------

const FUSION_PREFIX = "fusion:";

const MODEL_REF_PATHS: readonly { label: string; path: string[] }[] = [
  { label: "models.roles.default", path: ["models", "roles", "default"] },
  { label: "models.roles.explore", path: ["models", "roles", "explore"] },
  { label: "models.roles.title", path: ["models", "roles", "title"] },
  { label: "models.roles.browser", path: ["models", "roles", "browser"] },
  { label: "models.roles.plan_reviewer", path: ["models", "roles", "plan_reviewer"] },
  { label: "models.roles.boost_worker", path: ["models", "roles", "boost_worker"] },
  { label: "models.roles.boost_improver", path: ["models", "roles", "boost_improver"] },
  { label: "models.roles.approval", path: ["models", "roles", "approval"] },
  { label: "models.roles.image_gen", path: ["models", "roles", "image_gen"] },
  { label: "models.roles.compaction_evidence", path: ["models", "roles", "compaction_evidence"] },
  { label: "models.fusion.lead", path: ["models", "fusion", "lead"] },
  { label: "models.fusion.sidekick", path: ["models", "fusion", "sidekick"] },
  ...["explore", "execute", "review", "verify", "docs", "browser", "monitor"].map((kind) => ({
    label: `swarm.models.${kind}`,
    path: ["swarm", "models", kind],
  })),
];

const BUILTIN_LEVEL_SET = new Set(["off", "minimal", "low", "medium", "high", "xhigh", "max"]);

function isThinkingLevelToken(level: string): boolean {
  if (BUILTIN_LEVEL_SET.has(level)) return true;
  return level.length > 0 && level.length <= 32 && /^[a-z0-9._-]+$/.test(level);
}

function rewriteSingleModelSelector(
  selector: string,
  providerId: string,
  oldModelId: string,
  newModelId: string,
): string | null {
  const oldPrefix = `${providerId}/${oldModelId}`;
  const newPrefix = `${providerId}/${newModelId}`;
  if (selector === oldPrefix) return newPrefix;
  if (selector.startsWith(`${oldPrefix}:`)) {
    const level = selector.slice(oldPrefix.length + 1);
    if (isThinkingLevelToken(level)) return `${newPrefix}:${level}`;
  }
  return null;
}

/** 改写单条模型或 `fusion:lead+sidekick` selector 中的模型 ID，不匹配时返回 `null`。 */
export function rewriteModelSelector(
  selector: string,
  providerId: string,
  oldModelId: string,
  newModelId: string,
): string | null {
  if (selector.startsWith(FUSION_PREFIX)) {
    const rest = selector.slice(FUSION_PREFIX.length);
    const plus = rest.indexOf("+");
    if (plus < 0) return null;
    const lead = rest.slice(0, plus);
    const sidekick = rest.slice(plus + 1);
    const nextLead = rewriteSingleModelSelector(lead, providerId, oldModelId, newModelId);
    const nextSidekick = rewriteSingleModelSelector(sidekick, providerId, oldModelId, newModelId);
    if (!nextLead && !nextSidekick) return null;
    return `${FUSION_PREFIX}${nextLead ?? lead}+${nextSidekick ?? sidekick}`;
  }
  return rewriteSingleModelSelector(selector, providerId, oldModelId, newModelId);
}

function rewriteSingleProviderSelector(
  selector: string,
  oldProviderId: string,
  newProviderId: string,
): string | null {
  const prefix = `${oldProviderId}/`;
  if (!selector.startsWith(prefix)) return null;
  return `${newProviderId}/${selector.slice(prefix.length)}`;
}

/** 改写单条模型或 `fusion:lead+sidekick` selector 中的供应商前缀，不匹配时返回 `null`。 */
export function rewriteProviderSelector(
  selector: string,
  oldProviderId: string,
  newProviderId: string,
): string | null {
  if (selector.startsWith(FUSION_PREFIX)) {
    const rest = selector.slice(FUSION_PREFIX.length);
    const plus = rest.indexOf("+");
    if (plus < 0) return null;
    const lead = rest.slice(0, plus);
    const sidekick = rest.slice(plus + 1);
    const nextLead = rewriteSingleProviderSelector(lead, oldProviderId, newProviderId);
    const nextSidekick = rewriteSingleProviderSelector(sidekick, oldProviderId, newProviderId);
    if (!nextLead && !nextSidekick) return null;
    return `${FUSION_PREFIX}${nextLead ?? lead}+${nextSidekick ?? sidekick}`;
  }
  return rewriteSingleProviderSelector(selector, oldProviderId, newProviderId);
}

function rewriteModelRef(
  path: string[],
  selector: string,
  providerId: string,
  oldId: string,
  newId: string,
): string | null {
  if (path[2] === "compaction_evidence") {
    return selector === `${providerId}/${oldId}` ? `${providerId}/${newId}` : null;
  }
  return rewriteModelSelector(selector, providerId, oldId, newId);
}

/** 列出当前文档中引用了指定 `provider/model` 的角色或 Fusion 字段名。 */
export function findModelRefLabels(doc: unknown, providerId: string, modelId: string): string[] {
  const hits: string[] = [];
  for (const item of MODEL_REF_PATHS) {
    const raw = getPath(doc, item.path);
    if (
      typeof raw === "string" &&
      rewriteModelRef(item.path, raw, providerId, modelId, modelId) !== null
    ) {
      hits.push(item.label);
    }
  }
  return hits;
}

/** 在文档中原地重命名供应商下某个模型 ID，并同步当前文档内所有角色与 Fusion 引用。 */
export function renameModelInDoc(
  doc: Json,
  providerId: string,
  oldModelId: string,
  newModelId: string,
): { doc: Json; updatedRefs: number } {
  const srcPath = ["providers", providerId, "models", oldModelId];
  const prev = getPath(doc, srcPath);
  if (prev === undefined) return { doc, updatedRefs: 0 };
  let next = setPath(doc, srcPath, undefined);
  next = setPath(next, ["providers", providerId, "models", newModelId], structuredClone(prev));
  let updatedRefs = 0;
  for (const item of MODEL_REF_PATHS) {
    const raw = getPath(next, item.path);
    if (typeof raw !== "string") continue;
    const rewritten = rewriteModelRef(item.path, raw, providerId, oldModelId, newModelId);
    if (rewritten && rewritten !== raw) {
      next = setPath(next, item.path, rewritten);
      updatedRefs += 1;
    }
  }
  return { doc: next, updatedRefs };
}

/** 在文档中原地重命名供应商 ID，并同步当前文档内所有角色与 Fusion 引用。 */
export function renameProviderInDoc(
  doc: Json,
  oldProviderId: string,
  newProviderId: string,
): { doc: Json; updatedRefs: number } {
  const srcPath = ["providers", oldProviderId];
  const prev = getPath(doc, srcPath);
  if (prev === undefined) return { doc, updatedRefs: 0 };
  let next = setPath(doc, srcPath, undefined);
  next = setPath(next, ["providers", newProviderId], structuredClone(prev));
  let updatedRefs = 0;
  for (const item of MODEL_REF_PATHS) {
    const raw = getPath(next, item.path);
    if (typeof raw !== "string") continue;
    const rewritten = rewriteProviderSelector(raw, oldProviderId, newProviderId);
    if (rewritten && rewritten !== raw) {
      next = setPath(next, item.path, rewritten);
      updatedRefs += 1;
    }
  }
  return { doc: next, updatedRefs };
}

/** 递归合并普通对象（对齐 core `editor::merge_json`），不修改入参。 */
export function mergeJson(base: unknown, overlay: unknown): unknown {
  if (!isObject(base) || !isObject(overlay)) {
    return overlay === undefined ? base : overlay;
  }
  const next: Json = { ...base };
  for (const [key, value] of Object.entries(overlay)) {
    if (value === undefined) continue;
    next[key] = key in next ? mergeJson(next[key], value) : value;
  }
  return next;
}

function hasKeys(value: unknown): value is Json {
  return isObject(value) && Object.keys(value).length > 0;
}

/**
 * 补齐供应商/模型的模板字段（对齐 core `catalog::complete_view`），
 * 使乐观新增或修改的供应商、模型与通配规则在后台同步完成前立即可用。
 */
function completeOptimisticView(
  raw: Json,
  providerTemplate: unknown,
  modelTemplate: unknown,
): Json {
  const next: Json = { ...raw };
  const hasProviderTpl = hasKeys(providerTemplate);
  const hasModelTpl = hasKeys(modelTemplate);

  if (isObject(next.providers) && (hasProviderTpl || hasModelTpl)) {
    const providers: Json = {};
    for (const [pid, pval] of Object.entries(next.providers)) {
      const mergedProvider = hasProviderTpl
        ? (mergeJson(providerTemplate, pval) as Json)
        : isObject(pval)
          ? { ...pval }
          : pval;
      if (isObject(mergedProvider) && isObject(mergedProvider.models) && hasModelTpl) {
        const providerBody = mergedProvider.extra_body;
        const providerHeaders = mergedProvider.headers;
        const models: Json = {};
        for (const [mid, mval] of Object.entries(mergedProvider.models)) {
          const mergedModel = mergeJson(
            {
              ...modelTemplate,
              cache: mergedProvider.cache,
              timeout_secs: mergedProvider.timeout_secs,
              retry: mergedProvider.retry,
            },
            mval,
          ) as Json;
          if (isObject(mergedModel.compat)) {
            const compat: Json = { ...mergedModel.compat };
            if (
              mergedProvider.decision_dialect &&
              getPath(mval, ["compat", "decision_dialect"]) === undefined
            ) {
              compat.decision_dialect = mergedProvider.decision_dialect;
            }
            if (
              isObject(providerBody) &&
              (mergedProvider.api === "decisions" || mergedModel.decision !== true)
            ) {
              compat.extra_body = mergeJson(providerBody, compat.extra_body);
            }
            if (isObject(providerHeaders)) {
              compat.headers = mergeJson(providerHeaders, compat.headers);
            }
            mergedModel.compat = compat;
          }
          models[mid] = mergedModel;
        }
        mergedProvider.models = models;
      }
      providers[pid] = mergedProvider;
    }
    next.providers = providers;
  }

  if (isObject(next.defaults) && isObject(next.defaults.models) && hasModelTpl) {
    const models: Json = {};
    for (const [pat, mval] of Object.entries(next.defaults.models)) {
      models[pat] = mergeJson(modelTemplate, mval);
    }
    next.defaults = { ...next.defaults, models };
  }

  return next;
}

/**
 * 为乐观新增/克隆/重命名的模型或通配规则补齐字段元数据：若同层已有兄弟项，
 * 直接复用其字段模板替换路径键段，避免立即点进详情页时短暂空白。
 */
function deriveOptimisticFields(fields: ConfigField[], effective: Json): ConfigField[] {
  let cloned: ConfigField[] | null = null;
  const ensureCloned = () => {
    if (!cloned) cloned = [...fields];
    return cloned;
  };

  if (isObject(effective.providers)) {
    for (const [pid, pval] of Object.entries(effective.providers)) {
      if (!isObject(pval) || !isObject(pval.models)) continue;
      const modelIds = Object.keys(pval.models);
      const existingModels = new Set<string>();
      let templateModel: string | null = null;
      for (const field of fields) {
        if (field.path[0] === "providers" && field.path[1] === pid && field.path[2] === "models") {
          const mid = field.path[3];
          if (mid) {
            existingModels.add(mid);
            if (!templateModel) templateModel = mid;
          }
        }
      }
      if (!templateModel) continue;
      const templateFields = fields.filter(
        (field) =>
          field.path[0] === "providers" &&
          field.path[1] === pid &&
          field.path[2] === "models" &&
          field.path[3] === templateModel,
      );
      for (const mid of modelIds) {
        if (existingModels.has(mid)) continue;
        const target = ensureCloned();
        for (const tpl of templateFields) {
          const nextPath = [...tpl.path];
          nextPath[3] = mid;
          target.push({ ...tpl, path: nextPath });
        }
      }
    }
  }

  if (isObject(effective.defaults) && isObject(effective.defaults.models)) {
    const patterns = Object.keys(effective.defaults.models);
    const existingPatterns = new Set<string>();
    let templatePattern: string | null = null;
    for (const field of fields) {
      if (field.path[0] === "defaults" && field.path[1] === "models" && field.path[2]) {
        existingPatterns.add(field.path[2]);
        if (!templatePattern) templatePattern = field.path[2];
      }
    }
    if (templatePattern) {
      const templateFields = fields.filter(
        (field) =>
          field.path[0] === "defaults" &&
          field.path[1] === "models" &&
          field.path[2] === templatePattern,
      );
      for (const pat of patterns) {
        if (existingPatterns.has(pat)) continue;
        const target = ensureCloned();
        for (const tpl of templateFields) {
          const nextPath = [...tpl.path];
          nextPath[2] = pat;
          target.push({ ...tpl, path: nextPath });
        }
      }
    }
  }

  return cloned ?? fields;
}

/**
 * 基于最近一次服务端确认文档与本地修改后的 `document`，同步推导出乐观 `SettingsDocument`
 * （含 `effective` 与必要的新增模型/默认规则字段定义），让前端零等待生效。
 */
export function deriveOptimisticDoc(
  committed: SettingsDocument,
  nextDocument: Json,
  scope: ConfigScope,
  projectDocument?: Json,
): SettingsDocument {
  let merged = mergeJson(committed.inherited, nextDocument);
  if (scope === "global" && isObject(projectDocument)) {
    merged = mergeJson(merged, projectDocument);
  }
  const baseEffective: Json = isObject(merged) ? { ...merged } : {};

  // 保留插件声明注入到 effective 的动态配置默认值（它们不在 inherited 中）。
  if (isObject(committed.effective) && isObject(committed.effective.plugins)) {
    const mergedPlugins: Json = isObject(baseEffective.plugins) ? { ...baseEffective.plugins } : {};
    let touched = false;
    for (const [name, pval] of Object.entries(committed.effective.plugins)) {
      if (!isObject(pval) || !isObject(pval.config)) continue;
      const currentEntry = isObject(mergedPlugins[name]) ? (mergedPlugins[name] as Json) : {};
      const nextConfig = mergeJson(pval.config, currentEntry.config);
      mergedPlugins[name] = { ...currentEntry, config: nextConfig };
      touched = true;
    }
    if (touched) baseEffective.plugins = mergedPlugins;
  }

  const effective = completeOptimisticView(
    baseEffective,
    committed.provider_template,
    committed.model_template,
  );
  const fields = deriveOptimisticFields(committed.fields, effective);

  return {
    ...committed,
    document: nextDocument,
    effective,
    fields,
  };
}
