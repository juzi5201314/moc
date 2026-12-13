import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { PermissionRequestParams } from "@/protocol/types";
import * as transcript from "@/store/transcript";
import { PermissionCard, splitShellChain } from "./requests";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("splitShellChain 仅在顶层引号与括号外的 && 处断行，保留多行原样", () => {
  expect(
    splitShellChain(
      'tmpdir=$(mktemp -d) && echo "a && b" && (cd "$tmpdir" && ls) && rm -rf "$tmpdir"',
    ),
  ).toEqual(["tmpdir=$(mktemp -d)", 'echo "a && b"', '(cd "$tmpdir" && ls)', 'rm -rf "$tmpdir"']);
  expect(splitShellChain("echo 'a && b'")).toBeNull();
  expect(splitShellChain("echo a\necho b && echo c")).toBeNull();
});

it("危险命令按结构化详情分层渲染、高亮命中子句并将 Deny 置首", () => {
  const spy = vi.spyOn(transcript, "resolvePermission").mockImplementation(() => {});
  const request: PermissionRequestParams = {
    session_id: "ses_1",
    prompt_id: "p_1",
    request_id: "perm_1",
    tool_call_id: "call_1",
    tool_name: "bash",
    title: '确认危险命令（删除动态/未知路径）：rm -rf "$tmpdir"',
    body: "raw fallback body should stay hidden",
    details: {
      heading: "确认危险命令",
      category: "删除动态/未知路径",
      summary: "检测到目标无法静态确定的破坏性删除操作：$tmpdir。",
      command: 'tmpdir=$(mktemp -d) && ls "$tmpdir" && rm -rf "$tmpdir"',
      highlight: 'rm -rf "$tmpdir"',
      source: "safety_guard:posix_rm",
      note: "批准后仍按当前 permission 模式执行。",
    },
    dangerous: true,
    options: [
      { id: "allow_session", label: "Allow command for session", kind: "allow_session" },
      { id: "allow_once", label: "Allow once", kind: "allow_once" },
      { id: "reject_once", label: "Deny", kind: "reject_once" },
    ],
  };

  const view = render(<PermissionCard sessionId="ses_1" request={request} />);

  expect(view.getByText("确认危险命令")).toBeTruthy();
  expect(view.getByText("删除动态/未知路径")).toBeTruthy();
  expect(view.getByText("Bash").getAttribute("title")).toBe("Bash · safety_guard:posix_rm");
  expect(view.queryByText("raw fallback body should stay hidden")).toBeNull();

  const mark = view.container.querySelector("mark");
  expect(mark?.textContent).toBe('rm -rf "$tmpdir"');

  const actionButtons = Array.from(
    view.container.querySelectorAll("section > div:last-child button"),
  ).map((btn) => btn.textContent);
  expect(actionButtons).toEqual(["Deny", "Allow once", "Allow command for session"]);

  fireEvent.click(view.getByRole("button", { name: "Deny" }));
  expect(spy).toHaveBeenCalledWith("ses_1", "perm_1", "reject_once");

  const command = `set -eu\n# ${"准备目录 ".repeat(30)}\ntrap 'rm  -rf -- "$tmpdir"' EXIT\ngit status`;
  view.rerender(
    <PermissionCard
      sessionId="ses_1"
      request={{
        ...request,
        details: {
          ...request.details,
          category: "强制递归删除",
          summary: "该操作可能强制删除目录及其中的文件。",
          command,
          highlight: "rm  -rf",
          source: "(?i)\\brm\\b…",
        },
      }}
    />,
  );
  expect(view.container.querySelector("mark")?.textContent).toBe("rm  -rf");
  expect(view.container.querySelector("pre")?.textContent).toBe(command);
  expect(view.getByText("该操作可能强制删除目录及其中的文件。")).toBeTruthy();
  expect(view.queryByText("(?i)\\brm\\b…")).toBeNull();
  expect(view.getByText("Bash").getAttribute("title")).toBe("Bash · (?i)\\brm\\b…");
});

it("无结构化详情时回退展示 title 与 body，且普通权限将 Allow once 置首", () => {
  const request: PermissionRequestParams = {
    session_id: "ses_1",
    prompt_id: "p_1",
    request_id: "perm_2",
    tool_call_id: "call_2",
    tool_name: "read",
    title: "Allow read outside sandbox: /etc/hosts",
    body: "/etc/hosts",
    dangerous: false,
    options: [
      { id: "reject_once", label: "Deny", kind: "reject_once" },
      { id: "allow_once", label: "Allow once", kind: "allow_once" },
    ],
  };

  const view = render(<PermissionCard sessionId="ses_1" request={request} />);

  expect(view.getByText("Allow read outside sandbox: /etc/hosts")).toBeTruthy();
  expect(view.getByText("/etc/hosts")).toBeTruthy();
  expect(view.getByText("Read")).toBeTruthy();

  const actionButtons = Array.from(
    view.container.querySelectorAll("section > div:last-child button"),
  ).map((btn) => btn.textContent);
  expect(actionButtons).toEqual(["Allow once", "Deny"]);
});

it("带多档 scopes 时支持代码片段悬停预览、点击锁定，且悬停漂移不篡改提交范围", () => {
  const spy = vi.spyOn(transcript, "resolvePermission").mockImplementation(() => {});
  const command = "rm -r -- /tmp/moc-handoff-IOLOPrA9 && test ! -e /tmp/moc-handoff-IOLOPrA9";
  const request: PermissionRequestParams = {
    session_id: "ses_1",
    prompt_id: "p_1",
    request_id: "perm_scope",
    tool_call_id: "call_3",
    tool_name: "bash",
    title: "确认危险命令（删除工作区外路径）：rm -r -- /tmp/moc-handoff-IOLOPrA9",
    details: {
      heading: "确认危险命令",
      category: "删除工作区外路径",
      summary: "检测到作用于当前工作区之外的删除操作，目标：/tmp/moc-handoff-IOLOPrA9。",
      command,
      highlight: "rm -r -- /tmp/moc-handoff-IOLOPrA9",
      source: "safety_guard:posix_rm",
    },
    dangerous: true,
    options: [
      { id: "reject_once", label: "Deny", kind: "reject_once" },
      { id: "allow_once", label: "Allow once", kind: "allow_once" },
      {
        id: "allow_session",
        label: "Allow deleting /tmp/moc-handoff-IOLOPrA9 for session",
        kind: "allow_session",
        scopes: [
          {
            id: "allow_session",
            label: "Allow deleting /tmp/moc-handoff-IOLOPrA9 for session",
            summary: "/tmp/moc-handoff-IOLOPrA9",
            target: "command",
            highlight: { start: 0, end: 34 },
            trigger: { start: 14, end: 34 },
          },
          {
            id: "allow_session_dir:1",
            label: "Allow deleting in /tmp/* for session",
            summary: "/tmp/*",
            target: "command",
            highlight: { start: 0, end: 13 },
            trigger: { start: 9, end: 13 },
          },
        ],
      },
    ],
  };

  const view = render(<PermissionCard sessionId="ses_1" request={request} />);

  const tmpSeg = view.container.querySelector('[data-scope-id="allow_session_dir:1"]');
  expect(tmpSeg?.textContent).toBe("/tmp");
  if (!tmpSeg) throw new Error("missing /tmp scope segment");

  // 悬停预览：按钮临时显示 /tmp/*，移出后恢复默认锁定，不误提交
  fireEvent.mouseEnter(tmpSeg);
  expect(view.getByText("Allow deleting in /tmp/* for session")).toBeTruthy();
  fireEvent.mouseLeave(tmpSeg);
  expect(view.getByText("Allow deleting /tmp/moc-handoff-IOLOPrA9 for session")).toBeTruthy();

  // 点击锁定后，移走鼠标仍保持 /tmp/*，点按钮提交 allow_session_dir:1
  fireEvent.click(tmpSeg);
  fireEvent.mouseLeave(tmpSeg);
  const submitBtn = view
    .getByText("Allow deleting in /tmp/* for session")
    .closest("button") as HTMLButtonElement;
  fireEvent.click(submitBtn);
  expect(spy).toHaveBeenCalledWith("ses_1", "perm_scope", "allow_session_dir:1");
});

it("权限卡片范围下拉菜单按锁定档位展示永久允许快捷项并直接提交持久化 ID", async () => {
  const spy = vi.spyOn(transcript, "resolvePermission").mockImplementation(() => {});
  const request: PermissionRequestParams = {
    session_id: "ses_1",
    prompt_id: "p_persist",
    request_id: "perm_persist",
    tool_call_id: "call_persist",
    tool_name: "bash",
    title: "确认危险命令",
    dangerous: true,
    details: {
      heading: "确认危险命令",
      category: "删除工作区外路径",
      command: "rm -r /tmp/scratch",
      highlight: "rm -r /tmp/scratch",
    },
    options: [
      { id: "reject_once", label: "Deny", kind: "reject_once" },
      { id: "allow_once", label: "Allow once", kind: "allow_once" },
      {
        id: "allow_session",
        label: "Allow deleting /tmp/scratch for session",
        kind: "allow_session",
        scopes: [
          {
            id: "allow_session",
            label: "Allow deleting /tmp/scratch for session",
            summary: "/tmp/scratch",
            target: "command",
            highlight: { start: 0, end: 18 },
            trigger: { start: 11, end: 18 },
          },
          {
            id: "allow_session_dir:1",
            label: "Allow deleting in /tmp/* for session",
            summary: "/tmp/*",
            target: "command",
            highlight: { start: 0, end: 10 },
            trigger: { start: 6, end: 10 },
          },
          {
            id: "persist_project:allow_session_dir:1",
            label: "Always allow /tmp/* (Project)",
            summary: "/tmp/*",
            persist: "project",
            for_scope_id: "allow_session_dir:1",
            persist_rule: "/tmp",
          },
          {
            id: "persist_global:allow_session_dir:1",
            label: "Always allow /tmp/* (Global)",
            summary: "/tmp/*",
            persist: "global",
            for_scope_id: "allow_session_dir:1",
            persist_rule: "/tmp",
          },
        ],
      },
    ],
  };

  const view = render(<PermissionCard sessionId="ses_1" request={request} />);
  const trigger = view.getByRole("button", { name: "Choose permission scope" });
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false });
  fireEvent.click(trigger);

  const saveGlobal = await view.findByText("Save to Global");
  fireEvent.click(saveGlobal);
  expect(spy).toHaveBeenCalledWith("ses_1", "perm_persist", "persist_global:allow_session_dir:1");
});
