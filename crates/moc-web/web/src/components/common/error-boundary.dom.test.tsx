import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { Suspense } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { usePanel } from "@/store/panel";
import { diagnosticSummary, ErrorBoundary, isChunkLoadError, lazyRetry } from "./error-boundary";

// 模拟动态产物与检查面板标签内容，验证实际集成层的边界隔离效果。
const mockState = vi.hoisted(() => ({
  throwMermaid: false,
  throwWidget: false,
  throwSketch: false,
  throwTabKeys: new Set<string>(),
}));

vi.mock("@/components/ai-elements/mermaid-block", () => ({
  MermaidBlock: ({ code }: { code: string }) => {
    if (mockState.throwMermaid) {
      throw new Error("Mermaid syntax crash\n    at MermaidBlock (mermaid-block.tsx:97:1)");
    }
    return <div data-testid="mermaid-ok">{code}</div>;
  },
}));

vi.mock("@/components/ai-elements/widget-card", () => ({
  WidgetCard: ({ title }: { title?: string }) => {
    if (mockState.throwWidget) {
      throw new Error("Widget runtime crash");
    }
    return <div data-testid="widget-ok">{title ?? "widget"}</div>;
  },
}));

vi.mock("@/components/ai-elements/sketch-card", () => ({
  SketchCard: ({ title }: { title?: string }) => {
    if (mockState.throwSketch) {
      throw new Error("Sketch render crash");
    }
    return <div data-testid="sketch-ok">{title ?? "sketch"}</div>;
  },
}));

vi.mock("@/components/panels/registry", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/components/panels/registry")>();
  return {
    ...actual,
    TabContent: ({ sessionId, tab }: { sessionId: string; tab: { key: string } }) => {
      if (mockState.throwTabKeys.has(`${sessionId}:${tab.key}`)) {
        throw new Error(`Tab crashed: ${tab.key}`);
      }
      return <div data-testid="tab-ok">{`${sessionId}:${tab.key}`}</div>;
    },
  };
});

import { MessageResponse } from "@/components/ai-elements/message";
import { InspectorPanel } from "@/components/panels/inspector-panel";
import { SettingsContent, settingsModule } from "@/components/settings/settings-loading";

const initialLocale = useI18n.getState().locale;
const initialPanel = usePanel.getState();

function Boom({ message = "Unexpected render failure" }: { message?: string }): never {
  throw new Error(message);
}

function MaybeCrash({ sessionId }: { sessionId: string }) {
  if (sessionId === "bad-session") {
    throw new Error("Panel failed for bad session");
  }
  return <div data-testid="panel-content">{`Session ${sessionId}`}</div>;
}

beforeEach(() => {
  mockState.throwMermaid = false;
  mockState.throwWidget = false;
  mockState.throwSketch = false;
  mockState.throwTabKeys.clear();
  useI18n.setState({ locale: "en" });
  usePanel.setState(initialPanel);
  vi.spyOn(console, "error").mockImplementation(() => {});
  if (typeof globalThis.ResizeObserver === "undefined") {
    globalThis.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useI18n.setState({ locale: initialLocale });
  usePanel.setState(initialPanel);
});

describe("ErrorBoundary helpers", () => {
  it("identifies dynamic import and chunk load errors", () => {
    expect(
      isChunkLoadError(new TypeError("Failed to fetch dynamically imported module: /a.js")),
    ).toBe(true);
    expect(isChunkLoadError(new Error("Importing a module script failed."))).toBe(true);
    expect(isChunkLoadError(new Error("Loading chunk 42 failed"))).toBe(true);
    const named = new Error("boom");
    named.name = "ChunkLoadError";
    expect(isChunkLoadError(named)).toBe(true);
    expect(isChunkLoadError(new Error("Cannot read properties of undefined"))).toBe(false);
  });

  it("strips multiline stack traces from diagnostic summaries", () => {
    const summary = diagnosticSummary(
      new Error("First line only\n    at Component (src/App.tsx:10:2)\n    at render"),
    );
    expect(summary).toBe("First line only");
  });
});

describe("Root and chunk-aware ErrorBoundary", () => {
  it("renders localized full-page fallback with working Reload action and no raw stack trace", () => {
    const onReload = vi.fn();
    render(
      <ErrorBoundary variant="page" scope="root" allowRetry={false} onReload={onReload}>
        <Boom message={"Root crash\n    at App (App.tsx:10:1)"} />
      </ErrorBoundary>,
    );

    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Something went wrong");
    expect(alert.textContent).toContain("Root crash");
    expect(alert.textContent).not.toContain("at App (App.tsx:10:1)");
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Reload page" }));
    expect(onReload).toHaveBeenCalledTimes(1);
  });

  it("renders Chinese copy when locale is zh", () => {
    useI18n.setState({ locale: "zh" });
    render(
      <ErrorBoundary variant="page" scope="root" allowRetry={false} onReload={vi.fn()}>
        <Boom message="boom" />
      </ErrorBoundary>,
    );

    expect(screen.getByText("页面遇到意外错误")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reload page" })).toBeTruthy();
  });

  it("catches rejected dynamic import in lazyRetry, shows Retry and Reload, and recovers on Retry", async () => {
    let attempt = 0;
    const LazyRoute = lazyRetry(async () => {
      attempt += 1;
      if (attempt === 1) {
        throw new TypeError("Failed to fetch dynamically imported module: /assets/reports.js");
      }
      return { default: () => <div data-testid="route-loaded">Reports Ready</div> };
    });
    const onReload = vi.fn();

    render(
      <div>
        <header data-testid="shell-header">Shell Intact</header>
        <ErrorBoundary variant="panel" scope="route:reports" onReload={onReload}>
          <Suspense fallback={<div>loading</div>}>
            <LazyRoute />
          </Suspense>
        </ErrorBoundary>
      </div>,
    );

    await waitFor(() => {
      expect(screen.getByText("App updated or failed to load")).toBeTruthy();
    });
    expect(screen.getByTestId("shell-header")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    expect(onReload).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.getByTestId("route-loaded").textContent).toBe("Reports Ready");
    });
    expect(attempt).toBe(2);
  });

  it("isolates LazyModal chunk failures in a dismissible Dialog while keeping workspace intact", async () => {
    const onClose = vi.fn();
    const onReload = vi.fn();
    const FailingModal = lazyRetry(async () => {
      throw new TypeError("Failed to fetch dynamically imported module: /assets/doctor.js");
    });

    render(
      <div>
        <main data-testid="workspace-main">Active Chat</main>
        <ErrorBoundary variant="modal" active onClose={onClose} onReload={onReload}>
          <Suspense fallback={null}>
            <FailingModal />
          </Suspense>
        </ErrorBoundary>
      </div>,
    );

    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("App updated or failed to load");
    expect(screen.getByTestId("workspace-main")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    expect(onReload).toHaveBeenCalledTimes(1);

    // 点击底部文本 Close 按钮干净关闭弹窗。
    const closeButtons = screen.getAllByRole("button", { name: "Close" });
    fireEvent.click(closeButtons[0]);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("auto-resets panel error boundary when resetKeys change", () => {
    const { rerender } = render(
      <ErrorBoundary variant="panel" scope="panel:chat" resetKeys={["bad-session"]}>
        <MaybeCrash sessionId="bad-session" />
      </ErrorBoundary>,
    );

    expect(screen.getByText("This view couldn't be rendered")).toBeTruthy();

    rerender(
      <ErrorBoundary variant="panel" scope="panel:chat" resetKeys={["good-session"]}>
        <MaybeCrash sessionId="good-session" />
      </ErrorBoundary>,
    );

    expect(screen.getByTestId("panel-content").textContent).toBe("Session good-session");
  });
});

describe("SettingsContent chunk error alignment", () => {
  it("renders aligned chunk recovery copy with Retry and Reload buttons", async () => {
    let attempt = 0;
    const source = settingsModule(async () => {
      attempt += 1;
      if (attempt === 1) {
        throw new TypeError("Failed to fetch dynamically imported module: /assets/settings.js");
      }
      return () => <div data-testid="settings-ok">Settings Ready</div>;
    });

    render(<SettingsContent source={source}>{(Comp) => <Comp />}</SettingsContent>);

    await waitFor(() => {
      expect(screen.getByText("App updated or failed to load")).toBeTruthy();
    });
    expect(screen.getByRole("button", { name: "Reload" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.getByTestId("settings-ok")).toBeTruthy();
    });
  });
});

describe("InspectorPanel per-tab isolation", () => {
  it("isolates a crashing tab, recovers on tab/session switch, and allows closing the broken tab", () => {
    usePanel.getState().openTab("ses-1", { kind: "changes" });
    usePanel.getState().openTab("ses-1", { kind: "jobs" });
    usePanel.getState().openTab("ses-2", { kind: "changes" });
    mockState.throwTabKeys.add("ses-1:jobs");

    const { rerender } = render(
      <TooltipProvider>
        <InspectorPanel sessionId="ses-1" />
      </TooltipProvider>,
    );

    expect(screen.getByText("This view couldn't be rendered")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();

    // 切换到健康标签后自动重置错误状态。
    act(() => {
      usePanel.getState().activateTab("ses-1", "changes");
    });
    expect(screen.getByTestId("tab-ok").textContent).toBe("ses-1:changes");

    // 切回故障标签，再切换到另一会话也能自动恢复。
    act(() => {
      usePanel.getState().activateTab("ses-1", "jobs");
    });
    expect(screen.getByText("This view couldn't be rendered")).toBeTruthy();

    rerender(
      <TooltipProvider>
        <InspectorPanel sessionId="ses-2" />
      </TooltipProvider>,
    );
    expect(screen.getByTestId("tab-ok").textContent).toBe("ses-2:changes");

    // 回到 ses-1 点击 Close 移除损坏标签，露出剩余健康标签。
    rerender(
      <TooltipProvider>
        <InspectorPanel sessionId="ses-1" />
      </TooltipProvider>,
    );
    expect(screen.getByText("This view couldn't be rendered")).toBeTruthy();
    fireEvent.click(within(screen.getByRole("alert")).getByRole("button", { name: "Close" }));
    expect(screen.getByTestId("tab-ok").textContent).toBe("ses-1:changes");
  });
});

describe("MessageResponse inline artifact isolation", () => {
  it("isolates MermaidBlock crashes while preserving sibling markdown and composer", () => {
    mockState.throwMermaid = true;
    const markdown = "Before diagram\n\n```mermaid\ngraph TD\n  A --> B\n```\n\nAfter diagram";

    render(
      <div>
        <MessageResponse>{markdown}</MessageResponse>
        <input aria-label="Composer" defaultValue="follow up" />
      </div>,
    );

    expect(screen.getByText("Before diagram")).toBeTruthy();
    expect(screen.getByText("After diagram")).toBeTruthy();
    expect(screen.getByText("Failed to render this block")).toBeTruthy();
    expect(screen.getByLabelText("Composer")).toBeTruthy();

    mockState.throwMermaid = false;
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(screen.getByTestId("mermaid-ok")).toBeTruthy();
  });

  it("isolates WidgetCard and LazySketchCard crashes while preserving sibling blocks", async () => {
    mockState.throwWidget = true;
    mockState.throwSketch = true;
    const markdown = [
      "Intro paragraph",
      "",
      "```widget title=BrokenWidget",
      "<div>demo</div>",
      "```",
      "",
      "Middle paragraph",
      "",
      "```sketch title=BrokenSketch",
      '{"elements":[]}',
      "```",
      "",
      "Outro paragraph",
    ].join("\n");

    render(
      <MessageResponse allowWidgets allowSketches sessionId="ses-1">
        {markdown}
      </MessageResponse>,
    );

    await waitFor(() => {
      expect(screen.getAllByText("Failed to render this block")).toHaveLength(2);
    });
    expect(screen.getByText("Intro paragraph")).toBeTruthy();
    expect(screen.getByText("Middle paragraph")).toBeTruthy();
    expect(screen.getByText("Outro paragraph")).toBeTruthy();

    mockState.throwWidget = false;
    mockState.throwSketch = false;
    for (const btn of screen.getAllByRole("button", { name: "Retry" })) {
      fireEvent.click(btn);
    }

    await waitFor(() => {
      expect(screen.getByTestId("widget-ok")).toBeTruthy();
      expect(screen.getByTestId("sketch-ok")).toBeTruthy();
    });
  });
});
