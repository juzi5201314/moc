import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { fetchReportMonth, type ToolReport } from "@/lib/web-api";
import ReportsPage from "./reports-page";

vi.mock("@/lib/web-api", () => ({ fetchReportMonth: vi.fn() }));

const originalLocale = useI18n.getState().locale;
afterEach(() => {
  cleanup();
  useI18n.setState({ locale: originalLocale });
});

it("按严重程度排查报告，切换筛选时保留月度统计", async () => {
  useI18n.setState({ locale: "en" });
  const high: ToolReport = {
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
  vi.mocked(fetchReportMonth).mockResolvedValue({
    months: ["2026-12"],
    month: "2026-12",
    had_damage: false,
    records: [
      {
        ...high,
        fingerprint: "read",
        summary: "Missing cursor",
        tool: "read",
        severity: "low",
        occurrences: 14,
        error_code: undefined,
      },
      high,
    ],
  });

  render(<ReportsPage />);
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
