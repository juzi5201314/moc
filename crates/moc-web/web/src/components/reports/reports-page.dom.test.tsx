import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { fetchReportMonth, type ToolReport } from "@/lib/web-api";
import ReportsPage from "./reports-page";

vi.mock("@/lib/web-api", () => ({ fetchReportMonth: vi.fn() }));

const originalLocale = useI18n.getState().locale;
const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
afterEach(() => {
  cleanup();
  useI18n.setState({ locale: originalLocale });
  if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard);
  else Reflect.deleteProperty(navigator, "clipboard");
});

const anchorReport: ToolReport = {
  fingerprint: "anchor",
  summary: "Stale anchor",
  severity: "high",
  kind: "error_message",
  tool: "edit",
  tool_origin: "builtin",
  occurrences: 3,
  error_code: "E_ANCHOR_STALE",
  suggestion: "Show the affected range.",
  first_seen_at: "2026-12-01T12:00:00Z",
  last_seen_at: "2026-12-04T12:00:00Z",
  last_seen_ms: Date.parse("2026-12-04T12:00:00Z"),
  moc_version: "0.1.0",
  os: "linux",
  arch: "x86_64",
  provider: "openai",
  model: "gpt-5",
  mode: "default",
  engine: "ptc",
  subagent: false,
};

function showReports(records: ToolReport[]): void {
  useI18n.setState({ locale: "en" });
  vi.mocked(fetchReportMonth).mockResolvedValue({
    months: ["2026-12"],
    month: "2026-12",
    had_damage: false,
    records,
  });
  render(<ReportsPage />);
}

it("按严重程度排查报告，切换筛选时保留月度统计", async () => {
  showReports([
    {
      ...anchorReport,
      fingerprint: "read",
      summary: "Missing cursor",
      tool: "read",
      severity: "low",
      occurrences: 14,
      error_code: undefined,
    },
    anchorReport,
  ]);

  const list = within(await screen.findByRole("region", { name: "Reports" }));
  const details = within(screen.getByRole("complementary", { name: "Details" }));
  const overview = within(screen.getByRole("region", { name: "Monthly overview" }));
  expect(list.getAllByRole("listitem")[0].textContent).toContain("Stale anchor");
  expect(details.getByText("Show the affected range.")).toBeTruthy();
  expect(overview.getByText("17")).toBeTruthy();

  fireEvent.click(overview.getByRole("button", { name: "Low 1" }));
  expect(list.getAllByRole("listitem")).toHaveLength(1);
  expect(details.getByRole("heading", { name: "Missing cursor" })).toBeTruthy();
  expect(overview.getByText("17")).toBeTruthy();

  fireEvent.click(overview.getByRole("button", { name: "Low 1" }));
  fireEvent.change(list.getByRole("searchbox"), { target: { value: "e_anchor_stale" } });
  await waitFor(() => expect(list.getAllByRole("listitem")).toHaveLength(1));
  expect(details.getByText("E_ANCHOR_STALE")).toBeTruthy();
});

it("相同错误归组，展开后复制当前报告的 Markdown", async () => {
  const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const newer: ToolReport = {
    ...anchorReport,
    fingerprint: "anchor-newer",
    summary: "Anchor no longer resolves",
    cause: "Anchor moved.\n# Still unresolved",
    suggestion: "Return the new location.",
    severity: "medium",
    occurrences: 8,
    model: "gpt-5.1",
    moc_version: "0.2.0",
    last_seen_at: "2026-12-05T12:00:00Z",
    last_seen_ms: Date.parse("2026-12-05T12:00:00Z"),
  };
  showReports([
    newer,
    anchorReport,
    { ...anchorReport, fingerprint: "failure", kind: "failure", summary: "Edit stops" },
    { ...anchorReport, fingerprint: "no-code-a", error_code: undefined, summary: "Empty preview" },
    { ...anchorReport, fingerprint: "no-code-b", error_code: undefined, summary: "Missing hint" },
  ]);

  const list = within(await screen.findByRole("region", { name: "Reports" }));
  const details = within(screen.getByRole("complementary", { name: "Details" }));
  expect(list.getAllByRole("listitem")).toHaveLength(4);
  const row = within(list.getAllByRole("listitem")[0]);
  expect(row.getByText("Stale anchor")).toBeTruthy();
  expect(row.getByText("11")).toBeTruthy();
  expect(row.getByText("12-05")).toBeTruthy();

  const toggle = details.getByText("Reports (2)", { selector: "summary" });
  fireEvent.click(toggle);
  fireEvent.click(details.getByRole("button", { name: /Anchor no longer resolves.*gpt-5.1/ }));
  expect(details.getByRole("heading", { name: "Anchor no longer resolves" })).toBeTruthy();
  fireEvent.click(details.getByRole("button", { name: "Copy as Markdown" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledOnce());
  const markdown = writeText.mock.calls[0][0];
  expect(markdown).toContain("## Anchor no longer resolves");
  expect(markdown).toContain("- **Error code**: E\\_ANCHOR\\_STALE");
  expect(markdown).toContain("- **Occurrences**: 8");
  expect(markdown).toContain("> Anchor moved.\n> \\# Still unresolved");
  expect(markdown).toContain("> Return the new location.");
  expect(markdown).toContain("- **moc**: 0.2.0");
  expect(markdown).not.toContain("Show the affected range.");
});
