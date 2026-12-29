/**
 * 站点多语言配置：当前仅启用简体中文（作为根路径默认语言），
 * 预留扩展点以便后续接入 en 等其他语言而不破坏现有路由。
 */

export const DEFAULT_LOCALE = 'zh-cn' as const;

/** 当前实际构建并生成的语言列表。后续启用英文时追加 'en' 即可。 */
export const ENABLED_LOCALES = ['zh-cn'] as const;

export type Locale = (typeof ENABLED_LOCALES)[number];

export interface LocaleMeta {
  code: Locale;
  htmlLang: string;
  label: string;
  /** 默认语言挂载在根路径，其余语言挂载在 `/<code>` 前缀下。 */
  pathPrefix: string;
}

export const LOCALES: Record<Locale, LocaleMeta> = {
  'zh-cn': {
    code: 'zh-cn',
    htmlLang: 'zh-CN',
    label: '简体中文',
    pathPrefix: '',
  },
};

/** 供 astro.config.mjs 使用的 Starlight locales 映射。 */
export const STARLIGHT_LOCALES = {
  root: {
    label: LOCALES['zh-cn'].label,
    lang: LOCALES['zh-cn'].htmlLang,
  },
  // 未来启用英文站点时，取消下方注释并在 prepare.mjs 中同步英文文档源：
  // en: {
  //   label: 'English',
  //   lang: 'en',
  // },
};

/** 生成带语种前缀的站内绝对路径。 */
export function localePath(pathname: string, locale: Locale = DEFAULT_LOCALE): string {
  const normalized = pathname.startsWith('/') ? pathname : `/${pathname}`;
  const prefix = LOCALES[locale].pathPrefix;
  if (!prefix) return normalized;
  return normalized === '/' ? `${prefix}/` : `${prefix}${normalized}`;
}
