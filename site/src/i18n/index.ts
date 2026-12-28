import { DEFAULT_LOCALE, type Locale } from './config';
import type { SiteDictionary } from './schema';
import { zhCn } from './zh-cn';

const DICTIONARIES: Record<Locale, SiteDictionary> = {
  'zh-cn': zhCn,
};

export function getDictionary(locale: Locale = DEFAULT_LOCALE): SiteDictionary {
  return DICTIONARIES[locale] ?? DICTIONARIES[DEFAULT_LOCALE];
}

export * from './config';
export type { SiteDictionary } from './schema';
