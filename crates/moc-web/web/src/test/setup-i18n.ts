// Vitest 公共初始化：预加载中英双语字典，保证既有测试同步切换 locale 或直接调用 t() 时文案完整。

import { initI18n, useI18n } from "@/lib/i18n";

const initialLocale = useI18n.getState().locale;
await Promise.all([initI18n("zh"), initI18n("en")]);
useI18n.setState({ locale: initialLocale });
