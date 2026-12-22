import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  initI18n,
  isLocaleLoadedForTest,
  resetI18nForTest,
  setLanguage,
  t,
  useI18n,
  useT,
} from "./index";

function SampleLabel() {
  const translate = useT();
  return <span data-testid="label">{translate("fe.unsaved")}</span>;
}

describe("i18n 动态语言包加载", () => {
  const initialLang = document.documentElement.lang;

  beforeEach(() => {
    localStorage.clear();
    resetI18nForTest("en");
  });

  afterEach(async () => {
    cleanup();
    localStorage.clear();
    document.documentElement.lang = initialLang;
    await Promise.all([initI18n("zh"), initI18n("en")]);
    useI18n.setState({ locale: "en" });
  });

  it("字典未加载前 t() 平滑回退到键名，initI18n 仅加载目标语言", async () => {
    expect(isLocaleLoadedForTest("en")).toBe(false);
    expect(isLocaleLoadedForTest("zh")).toBe(false);
    expect(t("fe.unsaved")).toBe("fe.unsaved");

    await initI18n("en");

    expect(isLocaleLoadedForTest("en")).toBe(true);
    expect(isLocaleLoadedForTest("zh")).toBe(false);
    expect(useI18n.getState().locale).toBe("en");
    expect(t("fe.unsaved")).toBe("There are unsaved changes.");
  });

  it("initI18n('zh') 仅加载中文语言包而不拉取英文包", async () => {
    await initI18n("zh");

    expect(isLocaleLoadedForTest("zh")).toBe(true);
    expect(isLocaleLoadedForTest("en")).toBe(false);
    expect(useI18n.getState().locale).toBe("zh");
    expect(t("fe.unsaved")).toBe("存在未保存的修改。");
  });

  it("setLanguage 切换到未加载语言时按需拉取字典并触发 useT 组件重渲染", async () => {
    await initI18n("en");
    render(<SampleLabel />);
    expect(screen.getByTestId("label").textContent).toBe("There are unsaved changes.");

    act(() => {
      setLanguage("zh");
    });

    expect(document.documentElement.lang).toBe("zh-CN");
    expect(localStorage.getItem("moc-web-language")).toBe("zh");

    await waitFor(() => {
      expect(screen.getByTestId("label").textContent).toBe("存在未保存的修改。");
    });
    expect(isLocaleLoadedForTest("zh")).toBe(true);
    expect(useI18n.getState().locale).toBe("zh");
  });

  it("连续调用 setLanguage 时以最后一次目标语言为准", async () => {
    await initI18n("en");

    act(() => {
      setLanguage("zh");
      setLanguage("en");
    });

    await waitFor(() => {
      expect(isLocaleLoadedForTest("zh")).toBe(true);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(useI18n.getState().locale).toBe("en");
    expect(document.documentElement.lang).toBe("en");
    expect(t("fe.unsaved")).toBe("There are unsaved changes.");
  });
});
