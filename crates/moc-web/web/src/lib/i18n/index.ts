// webui 内建 i18n：类型化字典（zh 为主表，en 必须同键全集），不引第三方 i18n 依赖。
//
// locale 来源：`config/get` 返回的顶层 `language` 配置（""/"auto" 时按
// navigator.language 解析），由 store/connection.ts 在握手后调用 setLanguage。
// `useT` 订阅 locale 让组件随切换重渲染；非组件代码用模块级 `t()`。

import { create } from "zustand";
import type { zh } from "./zh";

export type Locale = "zh" | "en";

export type MsgKey = keyof typeof zh;

type Dict = Record<MsgKey, string>;

const dicts: Partial<Record<Locale, Dict>> = {};
const pendingLoads: Partial<Record<Locale, Promise<Dict>>> = {};
let languageSeq = 0;

export type I18nState = {
  locale: Locale;
  /** 字典异步就绪后递增，驱动已挂载组件在同 locale 下也能刷新文案。 */
  dictVersion: number;
};

function initialLocale(): Locale {
  if (typeof document !== "undefined" && document.documentElement.lang) {
    return document.documentElement.lang.toLowerCase().startsWith("zh") ? "zh" : "en";
  }
  return resolveLocale();
}

export const useI18n = create<I18nState>()(() => ({
  locale: initialLocale(),
  dictVersion: 0,
}));

/** 当前 locale（非 hook）；需随 locale 分支语法时使用。 */
export const currentLocale = () => useI18n.getState().locale;

/** `language` 配置原始值 → 有效 locale；auto/空/未知值按浏览器语言定。 */
export function resolveLocale(language?: string | null): Locale {
  if (language === "zh" || language === "en") return language;
  return typeof navigator !== "undefined" && navigator.language.toLowerCase().startsWith("zh")
    ? "zh"
    : "en";
}

/** 按需拉取单一语言字典，并发请求去重；失败时清理占位以便重试。 */
function loadLocale(locale: Locale): Promise<Dict> {
  const cached = dicts[locale];
  if (cached) return Promise.resolve(cached);
  const inflight = pendingLoads[locale];
  if (inflight) return inflight;
  const promise = (
    locale === "zh"
      ? import("./zh").then((module) => module.zh)
      : import("./en").then((module) => module.en)
  )
    .then((dict) => {
      dicts[locale] = dict;
      return dict;
    })
    .finally(() => {
      delete pendingLoads[locale];
    });
  pendingLoads[locale] = promise;
  return promise;
}

/** 启动前按当前生效 locale 动态加载单一字典，保证首帧 t()/useT() 同步命中。 */
export async function initI18n(locale: Locale = useI18n.getState().locale): Promise<Locale> {
  const seq = languageSeq;
  await loadLocale(locale);
  if (seq !== languageSeq) return useI18n.getState().locale;
  useI18n.setState((state) => ({
    locale,
    dictVersion: state.dictVersion + 1,
  }));
  return locale;
}

/** 握手后由 connection store 调用；language 是服务端 `language` 配置原值。 */
export function setLanguage(language?: string | null) {
  const locale = resolveLocale(language);
  const seq = ++languageSeq;
  if (typeof document !== "undefined") {
    document.documentElement.lang = locale === "zh" ? "zh-CN" : "en";
  }
  try {
    // 只镜像语言选择供首帧使用；auto 保留按浏览器语言计算的行为。
    localStorage.setItem(
      "moc-web-language",
      language === "zh" || language === "en" ? language : "auto",
    );
  } catch {
    // 存储不可用时，下一次首帧仍可按浏览器语言显示。
  }
  if (dicts[locale]) {
    if (locale !== useI18n.getState().locale) useI18n.setState({ locale });
    return;
  }
  // 首次配置水合前若服务端语言与首帧不同，按需拉取目标字典后再切换渲染。
  void loadLocale(locale)
    .then(() => {
      if (seq !== languageSeq) return;
      useI18n.setState((state) => ({
        locale,
        dictVersion: state.dictVersion + 1,
      }));
    })
    .catch(() => undefined);
}

/** 翻译：`{name}` 形式的占位符由 vars 填充；缺键或字典未就绪时返回键名。 */
export function t(key: MsgKey, vars?: Record<string, string | number>): string {
  const text = dicts[useI18n.getState().locale]?.[key] ?? key;
  if (!vars) return text;
  return text.replace(/\{(\w+)\}/g, (raw, name: string) =>
    vars[name] === undefined ? raw : String(vars[name]),
  );
}

/** 组件入口：订阅 locale 与字典版本，切换或异步加载完成时触发重渲染。 */
export function useT() {
  useI18n((state) => state.locale);
  useI18n((state) => state.dictVersion);
  return t;
}

/** 仅测试使用：判断指定语言字典是否已加载。 */
export function isLocaleLoadedForTest(locale: Locale): boolean {
  return Boolean(dicts[locale]);
}

/** 仅测试使用：清空已缓存字典与并发请求状态。 */
export function resetI18nForTest(locale: Locale = initialLocale()) {
  languageSeq += 1;
  delete dicts.zh;
  delete dicts.en;
  delete pendingLoads.zh;
  delete pendingLoads.en;
  useI18n.setState({ locale, dictVersion: 0 });
}
