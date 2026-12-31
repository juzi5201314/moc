import { beforeEach, describe, expect, it } from "vitest";
import {
  annotationAt,
  colorNotes,
  formatLineRange,
  hasLeadingMatchingTitle,
  pickConfirmPlan,
  planVersionChain,
  rangeFromSelection,
  sourceLines,
  splitSuggestion,
} from "@/lib/plan-annotation";
import { parsePlanFeedback, planFeedbackTitle } from "@/lib/plan-feedback";
import type { PlanInfo } from "@/protocol/types";

describe("sourceLines", () => {
  it("末尾换行不额外多出一行", () => {
    expect(sourceLines("# 计划\n\n1. 先看代码\n")).toEqual(["# 计划", "", "1. 先看代码"]);
    expect(sourceLines("")).toEqual([]);
  });
});

it("区分计划总评、替换建议内的标题和普通消息", () => {
  const header =
    "Review notes for plan plan_2 (v2: 计划 (草案)) at local://plan_2.md. Revise, then call exit_plan.\n\n";
  expect(planFeedbackTitle(`${header.slice(0, -25)}…`)).toBe("Plan v2 · 计划 (草案)");
  expect(parsePlanFeedback(`${header}### Overall\n只改标题。\n`)?.text).toBe("只改标题。");
  const body = "```suggestion\n开头\n\n### Overall\n结尾\n```";
  const message = `${header}### 1. Lines 1-2\nOriginal:\n> 行一\n> 行二\nNote:\n${body}\n`;
  expect(parsePlanFeedback(message)?.notes).toEqual([
    { id: "1", range: "L1–2", quote: "行一\n行二", body },
  ]);
  const selected = `${header}### 1. Lines 1-2\nOriginal:\n> 行一\n> 行二\nSelected text:\n> 一\n> 行\nNote:\n改这里\n`;
  expect(parsePlanFeedback(selected)?.notes).toEqual([
    { id: "1", range: "L1–2", quote: "一\n行", body: "改这里" },
  ]);
  expect(parsePlanFeedback(`${header}用户手写的内容`)).toBeNull();
  expect(parsePlanFeedback("### Overall\n只改标题。\n")).toBeNull();
});

describe("suggestion 围栏", () => {
  it("没有围栏时返回 null", () => {
    expect(splitSuggestion("这一行太笼统")).toBeNull();
  });

  it("拆出意见与替换文本", () => {
    const body = "太笼统\n\n```suggestion\n1. 先看 InspectorPanel\n```";
    expect(splitSuggestion(body)).toEqual({
      note: "太笼统",
      suggestion: "1. 先看 InspectorPanel",
    });
  });
});

it("同段批注按稳定 ID 分色，编辑正文不改变配色", () => {
  const notes = Array.from({ length: 6 }, (_, i) => ({
    id: `note-${i}`,
    start_line: 3,
    end_line: 3,
    body: "修改这里",
  }));
  const colors = colorNotes(notes).map((note) => note.color);
  expect(new Set(colors).size).toBe(notes.length);
  expect(
    colorNotes(notes.map((item) => ({ ...item, body: "改过的意见" }))).map((n) => n.color),
  ).toEqual(colors);
  expect(colorNotes(notes.slice(0, 3)).map((n) => n.color)).toEqual(colors.slice(0, 3));
});

describe("annotationAt", () => {
  it("按行范围命中批注", () => {
    const annotations = [
      { id: "a1", start_line: 2, end_line: 4, quote: "", body: "改这里" },
      { id: "a2", start_line: 7, end_line: 7, quote: "", body: "别动" },
    ];
    expect(annotationAt(annotations, 3)?.id).toBe("a1");
    expect(annotationAt(annotations, 5)).toBeUndefined();
    expect(annotationAt(annotations, 7)?.id).toBe("a2");
  });
});

describe("plan version chain & helpers", () => {
  const makePlan = (overrides: Partial<PlanInfo>): PlanInfo => ({
    plan_id: "p1",
    title: "重构计划",
    path: "local://p1.md",
    markdown: "# 重构计划\n\n步骤一",
    status: "submitted",
    version: 1,
    ...overrides,
  });

  it("正确推导版本链、优先挑选待审计划并去重首行匹配标题", () => {
    const v1 = makePlan({ plan_id: "p1", status: "superseded", version: 1 });
    const v2 = makePlan({
      plan_id: "p2",
      previous_plan_id: "p1",
      status: "submitted",
      version: 2,
    });
    const other = makePlan({ plan_id: "p9", status: "approved", version: 5 });

    const chain = planVersionChain([v1, v2, other], v1);
    expect(chain.versions.map((p) => p.plan_id)).toEqual(["p1", "p2"]);
    expect(chain.newer?.plan_id).toBe("p2");
    expect(chain.latest.plan_id).toBe("p2");

    // 即使另一个已批准计划版本号更高，/confirm-plan 仍优先打开待审计划。
    expect(pickConfirmPlan([v1, v2, other])?.plan_id).toBe("p2");
    expect(formatLineRange(5, 5)).toBe("L5");
    expect(formatLineRange(5, 9)).toBe("L5–9");
    expect(hasLeadingMatchingTitle("\n# 重构计划\n\n内容", "重构计划")).toBe(true);
    expect(hasLeadingMatchingTitle("直接正文", "重构计划")).toBe(false);
  });
});

describe("rangeFromSelection", () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <div id="root">
        <p data-line-start="3" data-line-end="3">先看代码</p>
        <p data-line-start="5" data-line-end="6">再做修改</p>
      </div>`;
  });

  it("跨块的选区覆盖首尾块的整个行范围", () => {
    const [first, second] = Array.from(document.querySelectorAll("p"));
    const range = document.createRange();
    range.setStart(first.firstChild as Text, 0);
    range.setEnd(second.firstChild as Text, 2);
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    expect(rangeFromSelection(selection)).toEqual({ startLine: 3, endLine: 6 });
  });

  it("选区为空时返回 null", () => {
    const selection = window.getSelection();
    selection?.removeAllRanges();
    expect(rangeFromSelection(selection)).toBeNull();
  });
});
