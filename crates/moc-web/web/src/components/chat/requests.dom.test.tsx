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
