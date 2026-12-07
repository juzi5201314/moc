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

/**
 * 模型 `input` 在 catalog 里是 choice（`text` / `text, image`），文档里却存成字符串数组；
 * 与 core `catalog.rs` 的特判保持一致。
 */
export function choiceValue(path: string[], option: string): unknown {
  const modelInput = path.at(-1) === "input" && path.includes("models");
  return modelInput ? option.split(",").map((item) => item.trim()) : option;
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
          const mergedModel = mergeJson(modelTemplate, mval) as Json;
          if (isObject(mergedModel.compat)) {
            const compat: Json = { ...mergedModel.compat };
            if (isObject(providerBody)) {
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
