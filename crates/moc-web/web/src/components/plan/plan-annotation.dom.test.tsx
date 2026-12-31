import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import type { PlanInfo } from "@/protocol/types";
import { selectPlanDraft, usePlanReview } from "@/store/plan-review";
import { PlanReview } from "./plan-review";

const plan: PlanInfo = {
  plan_id: "p1",
  title: "审阅",
  markdown: "- 保留 **Shell** 只读提示，检查 `MCP` 和其他提示。",
  path: "local://p1.md",
  status: "submitted",
};

function review(info = plan) {
  return render(
    <TooltipProvider>
      <PlanReview sessionId="s" plan={info} busy={false} actionError={null} onAction={vi.fn()} />
    </TooltipProvider>,
  );
}

afterEach(() => {
  cleanup();
  window.getSelection()?.removeAllRanges();
  usePlanReview.setState(usePlanReview.getInitialState());
});

it("同段选区和批注同色，折叠后能从原文定位并原位编辑", async () => {
  const store = usePlanReview.getState();
  const first = { id: "a", start_line: 1, end_line: 1, quote: "保留 Shell", body: "第一条" };
  store.saveAnnotation("s", "p1", first);
  const view = review();
  const range = document.createRange();
  range.selectNodeContents(view.getByText("MCP"));
  range.getBoundingClientRect = () => new DOMRect(40, 80, 100, 20);
  window.getSelection()?.addRange(range);
  fireEvent.mouseUp(window);
  fireEvent.click(within(view.getByRole("toolbar")).getByText(t("pr.annotate")));
  const draft = selectPlanDraft(usePlanReview.getState(), "s", "p1").editor;
  expect(draft?.quote).toBe("MCP");
  const input = view.getByRole("textbox", { name: t("pr.body_ph") });
  fireEvent.change(input, { target: { value: "第二条" } });
  fireEvent.click(view.getByText(t("pr.save")));
  expect(selectPlanDraft(usePlanReview.getState(), "s", "p1").annotations[1].id).toBe(draft?.id);
  const rows = view.container.querySelectorAll<HTMLElement>("[data-annotation-id]");
  const marks = view.container.querySelectorAll<HTMLElement>("[data-note-number]");
  expect(rows).toHaveLength(2);
  expect(marks).toHaveLength(2);
  expect(marks[0].closest("strong")).toBeTruthy();
  expect(marks[1].closest("code")).toBeTruthy();
  const color = (el: HTMLElement) => el.style.getPropertyValue("--note-color");
  expect(color(marks[0])).not.toBe(color(marks[1]));
  expect(color(rows[0])).toBe(color(marks[0]));
  expect(color(rows[1])).toBe(color(marks[1]));
  fireEvent.pointerEnter(rows[0]);
  expect(view.container.querySelectorAll(".moc-note-mark[data-active]")).toHaveLength(2);
  fireEvent.pointerLeave(rows[0]);
  const count = view.getByRole("button", { name: t("pm.collapse", { n: 2 }) });
  fireEvent.click(count);
  expect(rows[0].closest("[hidden]")).toBeTruthy();
  fireEvent.click(view.getByText("MCP"));
  await waitFor(() => expect(rows[1].contains(document.activeElement)).toBe(true));
  expect(count.getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(within(rows[0]).getByLabelText(t("pr.edit")));
  const editor = within(rows[0]).getByRole("textbox");
  expect(rows[0].querySelectorAll('[data-plan-inline-slot="editor"] button')).toHaveLength(2);
  fireEvent.change(editor, { target: { value: "修改第一条" } });
  fireEvent.keyDown(editor, { key: "Enter", ctrlKey: true });
  expect(selectPlanDraft(usePlanReview.getState(), "s", "p1").annotations[0]).toEqual({
    ...first,
    body: "修改第一条",
  });
  expect(rows[0].textContent).toContain("修改第一条");
  expect(color(rows[0])).toBe(color(marks[0]));
});

it("已提交批注默认隐藏，重复引文只标整段，仍可查看旧建议", () => {
  const view = review({
    ...plan,
    status: "revised",
    annotations: [
      { id: "a", start_line: 1, end_line: 1, quote: "提示", body: "```suggestion\n旧建议\n```" },
    ],
  });
  expect(view.queryByText("旧建议")).toBeNull();
  fireEvent.click(view.getByLabelText(`${t("pr.toggle_submitted")} (1)`));
  expect(view.getByText("旧建议")).toBeTruthy();
  expect(view.container.querySelector("li[data-annotated]")).toBeTruthy();
  expect(view.container.querySelector(".moc-note-mark")).toBeNull();
  expect(view.queryByLabelText(t("pr.edit"))).toBeNull();
});
