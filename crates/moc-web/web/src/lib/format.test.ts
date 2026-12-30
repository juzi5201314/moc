import { afterEach, expect, it, vi } from "vitest";
import { clockTime } from "./format";
import { useI18n } from "./i18n";

const initialLocale = useI18n.getState().locale;
afterEach(() => {
  vi.unstubAllEnvs();
  useI18n.setState({ locale: initialLocale });
});

it("复用时钟格式时仍跟随系统时区和时间戳对应的夏令时", () => {
  for (const locale of ["zh", "en"] as const) {
    useI18n.setState({ locale });
    for (const zone of ["UTC", "America/New_York", "Asia/Kathmandu"]) {
      vi.stubEnv("TZ", zone);
      for (const at of [Date.UTC(2026, 0, 1, 4, 15), Date.UTC(2026, 6, 1, 4, 15)]) {
        expect(clockTime(at)).toBe(
          new Date(at).toLocaleTimeString(locale === "zh" ? "zh-CN" : "en-US", {
            hour: "2-digit",
            minute: "2-digit",
            timeZone: zone,
          }),
        );
      }
    }
  }
});

it("超出 Date 范围的有限时间戳与无效日期一样显示，不抛出异常", () => {
  for (const at of [Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER, NaN]) {
    expect(clockTime(at)).toBe(new Date(at).toLocaleTimeString());
  }
});
