// 面板标签种类注册表：统一派生标签图标、标题、状态徽标、右键能力与正文渲染。
// 各 kind 的动态元信息按需订阅，避免无关 store 更新引起整条标签条重渲染。

import {
  BotIcon,
  CodeXmlIcon,
  FileDiffIcon,
  GitCompareArrowsIcon,
  GlobeIcon,
  ListChecksIcon,
  ListTodoIcon,
  MessagesSquareIcon,
  NetworkIcon,
  PencilIcon,
  SquareTerminalIcon,
} from "lucide-react";
import { lazy, type ReactNode, Suspense } from "react";
import { FileTabView } from "@/components/files/editor-area";
import { AgentTabView } from "@/components/panels/agent-panel";
import { BrowserPanel } from "@/components/panels/browser-panel";
import { relativeToCwd } from "@/components/panels/diff-file";
import { ChangesTabView, DiffTabView } from "@/components/panels/diff-panel";
import { BtwTab } from "@/components/panels/inspector-tabs";
import { JobsPanel } from "@/components/panels/jobs-panel";
import { WorkflowRunsPanel, WorkflowRunTabView } from "@/components/workflow/workflow-run-panel";
import {
  artifactKindOf,
  findArtifactContextTitle,
  findSessionArtifactWriteTitle,
  planIdFromUri,
  resolveArtifactTitle,
} from "@/lib/artifacts";
import { FileTypeIcon } from "@/lib/file-icon";
import { useT } from "@/lib/i18n";
import { useBrowser } from "@/store/browser";
import { useBtw } from "@/store/btw";
import { targetKey, useFiles } from "@/store/files";
import type { PanelTab, TabRef } from "@/store/panel";
import { selectPlanDraftCount, usePlanReview } from "@/store/plan-review";
import { useSessions } from "@/store/sessions";
import { sketchArtifactKey, useSketchArtifacts } from "@/store/sketch-artifacts";
import { useTerminals } from "@/store/terminal";
import { useTranscript } from "@/store/transcript";
import { useWidgetArtifacts, widgetArtifactKey } from "@/store/widget-artifacts";
import { selectSessionWorkflow, useWorkflow } from "@/store/workflow";

// 终端整页懒加载：xterm 依赖大，不进主包。
const TerminalTabView = lazy(() =>
  import("@/components/terminal/terminal-tab").then((module) => ({
    default: module.TerminalTabView,
  })),
);

export type TabMeta = {
  icon: ReactNode;
  title: string;
  tooltip: string;
  /** 文件是否有未保存草稿。 */
  dirty?: boolean;
  /** 已退出的终端等弱化标题样式。 */
  muted?: boolean;
  /** 轻量行内状态：脉冲点、计数或退出码。 */
  badge?: ReactNode;
  /** 可复制到剪贴板的路径或 URI。 */
  copyText?: string;
  /** 可在 Explorer 中定位的 fs 路径或资源 URI。 */
  revealTarget?: { kind: "fs"; path: string } | { kind: "resource"; uri: string };
};

function basenameOf(raw: string): string {
  return raw.split(/[\\/]/).filter(Boolean).at(-1) ?? raw;
}

/** 根据标签 ref 按需订阅最小状态，返回标签展示所需的全部元信息。 */
export function useTabMeta(sessionId: string, ref: TabRef): TabMeta {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const cwd = useTranscript((state) =>
    isDraft ? undefined : state.bySession[sessionId]?.info.cwd,
  );
  const draftCwd = useSessions((state) => (isDraft ? state.draftSession?.cwd : undefined));
  const effectiveCwd = cwd ?? draftCwd;

  // file 脏状态与面向用户会话工件的自然语言标题源
  const fileKey = ref.kind === "file" ? targetKey(ref.target) : null;
  const userArtifactUri =
    ref.kind === "file" && ref.target.kind === "resource" && artifactKindOf(ref.target.uri)
      ? ref.target.uri
      : null;
  const userArtifactKind = userArtifactUri ? artifactKindOf(userArtifactUri) : null;
  const artifactPlanId = userArtifactUri ? planIdFromUri(userArtifactUri) : null;
  const fileDirty = useFiles((state) => {
    if (!fileKey) return false;
    const item = state.bySession[sessionId]?.tabs.find((tab) => targetKey(tab.target) === fileKey);
    return Boolean(item && item.draft !== undefined && item.draft !== item.content);
  });
  const resourceTitle = useFiles((state) =>
    userArtifactUri ? state.bySession[sessionId]?.resourceTitles?.[userArtifactUri] : undefined,
  );
  const resourceContent = useFiles((state) => {
    if (!userArtifactUri || !fileKey) return undefined;
    return state.bySession[sessionId]?.tabs.find((tab) => targetKey(tab.target) === fileKey)
      ?.content;
  });
  const cachedWidgetContent = useWidgetArtifacts((state) =>
    userArtifactUri && userArtifactKind === "widget"
      ? state.entries[widgetArtifactKey(sessionId, userArtifactUri)]?.content
      : undefined,
  );
  const cachedSketchContent = useSketchArtifacts((state) =>
    userArtifactUri && userArtifactKind === "sketch"
      ? state.entries[sketchArtifactKey(sessionId, userArtifactUri)]?.content
      : undefined,
  );
  const artifactPlan = useTranscript((state) =>
    artifactPlanId
      ? state.bySession[sessionId]?.plans.find((plan) => plan.plan_id === artifactPlanId)
      : undefined,
  );
  const artifactPlanMultiVersion = useTranscript((state) => {
    if (!artifactPlanId || !artifactPlan) return false;
    const plans = state.bySession[sessionId]?.plans;
    if (!plans || plans.length < 2) return false;
    return plans.some(
      (item) =>
        item.plan_id !== artifactPlan.plan_id &&
        (item.previous_plan_id === artifactPlan.plan_id ||
          artifactPlan.previous_plan_id === item.plan_id ||
          item.title === artifactPlan.title),
    );
  });
  const artifactPlanDraftCount = usePlanReview((state) =>
    artifactPlanId ? selectPlanDraftCount(state, sessionId, artifactPlanId) : 0,
  );
  const artifactPlanTitle = artifactPlan?.title;
  // 仅返回单条字符串，让 Zustand 用 Object.is 过滤流式正文更新，避免无关重渲染。
  const widgetFenceTitle = useTranscript((state) => {
    if (!userArtifactUri || (userArtifactKind !== "widget" && userArtifactKind !== "sketch")) {
      return undefined;
    }
    return findArtifactContextTitle(
      state.bySession[sessionId]?.blocks,
      userArtifactUri,
      userArtifactKind,
    ).widgetFenceTitle;
  });
  const artifactLinkLabel = useTranscript((state) => {
    if (!userArtifactUri || !userArtifactKind || userArtifactKind === "plan") return undefined;
    return findArtifactContextTitle(
      state.bySession[sessionId]?.blocks,
      userArtifactUri,
      userArtifactKind,
    ).linkLabel;
  });
  const artifactWriteTitle = useTranscript((state) => {
    if (!userArtifactUri || !userArtifactKind || userArtifactKind === "plan") return undefined;
    return findSessionArtifactWriteTitle(state.bySession[sessionId]?.blocks, userArtifactUri);
  });

  // terminal 元信息
  const ptyId = ref.kind === "terminal" ? ref.ptyId : null;
  const pty = useTerminals((state) =>
    ptyId !== null && effectiveCwd
      ? state.byCwd[effectiveCwd]?.items.find((item) => item.id === ptyId)
      : undefined,
  );

  // changes 计数
  const changesCount = useTranscript((state) => {
    if (ref.kind !== "changes") return 0;
    const diffs = state.bySession[sessionId]?.diffs;
    if (!diffs || diffs.length === 0) return 0;
    return new Set(diffs.flatMap((record) => record.diff.files.map((file) => file.path))).size;
  });

  // btw 运行态
  const btwBusy = useBtw((state) =>
    ref.kind === "btw" ? state.threads[sessionId]?.inflight != null : false,
  );

  // browser 运行态
  const browserState = useBrowser((state) =>
    ref.kind === "browser" ? state.bySession[sessionId]?.state : undefined,
  );

  // jobs 运行中计数
  const jobsRunning = useTranscript((state) => {
    if (ref.kind !== "jobs") return 0;
    const jobs = state.bySession[sessionId]?.jobs;
    if (!jobs) return 0;
    return Object.values(jobs).filter((job) => job.status === "running").length;
  });

  // workflow 状态（按会话隔离）
  const runId = ref.kind === "workflow" ? ref.runId : null;
  const workflowRun = useWorkflow((state) =>
    runId ? selectSessionWorkflow(state, sessionId).runs[runId] : undefined,
  );
  const workflowSummary = useWorkflow((state) =>
    runId
      ? selectSessionWorkflow(state, sessionId).runList.find((item) => item.run_id === runId)
      : undefined,
  );
  const workflowsActive = useWorkflow((state) => {
    if (ref.kind !== "workflows") return 0;
    return Object.values(selectSessionWorkflow(state, sessionId).runs).filter(
      (v) => v.status?.state === "running" || v.status?.state === "pending",
    ).length;
  });

  // agent 元信息
  const agentId = ref.kind === "agent" ? ref.agentId : null;
  const agentInfo = useTranscript((state) =>
    agentId ? state.bySession[sessionId]?.agents[agentId] : undefined,
  );
  const agentViewTitle = useTranscript((state) =>
    agentId ? state.bySession[agentId]?.info.title : undefined,
  );

  switch (ref.kind) {
    case "file": {
      const raw = ref.target.kind === "fs" ? ref.target.path : ref.target.uri;
      const name = basenameOf(raw);
      const display = ref.target.kind === "fs" ? relativeToCwd(raw, effectiveCwd) : raw;
      const resolvedTitle = userArtifactUri
        ? resolveArtifactTitle({
            uri: userArtifactUri,
            name,
            kind: userArtifactKind ?? undefined,
            planTitle: artifactPlanTitle,
            backendTitle: resourceTitle ?? artifactWriteTitle,
            content: resourceContent ?? cachedWidgetContent ?? cachedSketchContent,
            widgetFenceTitle,
            linkLabel: artifactLinkLabel,
          })
        : name;
      const title =
        userArtifactKind === "plan" && artifactPlanMultiVersion && artifactPlan?.version
          ? `${resolvedTitle} · v${artifactPlan.version}`
          : resolvedTitle;
      const icon =
        userArtifactKind === "plan" ? (
          <ListChecksIcon className="size-3.5 shrink-0 text-muted-foreground" />
        ) : userArtifactKind === "widget" ? (
          <CodeXmlIcon className="size-3.5 shrink-0 text-muted-foreground" />
        ) : userArtifactKind === "sketch" ? (
          <PencilIcon className="size-3.5 shrink-0 text-muted-foreground" />
        ) : (
          <FileTypeIcon name={name} className="size-3.5 shrink-0" />
        );
      const planHasDrafts =
        userArtifactKind === "plan" &&
        artifactPlan?.status === "submitted" &&
        artifactPlanDraftCount > 0;
      return {
        icon,
        title,
        tooltip: userArtifactUri ? title : display,
        dirty: fileDirty,
        badge: planHasDrafts ? (
          <span className="size-1.5 shrink-0 rounded-full bg-brand" />
        ) : undefined,
        copyText: display,
        revealTarget: ref.target,
      };
    }
    case "diff": {
      const name = basenameOf(ref.path);
      const display = relativeToCwd(ref.path, effectiveCwd);
      const isUri = /^[\w+.-]+:\/\//.test(ref.path);
      return {
        icon: <FileDiffIcon className="size-3.5 shrink-0 text-muted-foreground" />,
        title: name,
        tooltip: `Diff · ${display}`,
        copyText: display,
        revealTarget: isUri ? { kind: "resource", uri: ref.path } : { kind: "fs", path: ref.path },
      };
    }
    case "changes":
      return {
        icon: <GitCompareArrowsIcon className="size-3.5 shrink-0" />,
        title: t("insp.changes"),
        tooltip: t("insp.changes"),
        badge:
          changesCount > 0 ? (
            <span className="min-w-4 rounded-full bg-foreground/10 px-1 text-center text-2xs leading-4 tabular-nums text-muted-foreground">
              {changesCount}
            </span>
          ) : undefined,
      };
    case "terminal": {
      const shell = pty ? basenameOf(pty.shell) : t("insp.terminal");
      const rel =
        pty && effectiveCwd && pty.cwd !== effectiveCwd && pty.cwd.startsWith(effectiveCwd)
          ? ` · ${pty.cwd.slice(effectiveCwd.length + 1)}`
          : "";
      return {
        icon: <SquareTerminalIcon className="size-3.5 shrink-0" />,
        title: `${shell}${rel}`,
        tooltip: pty ? `${pty.shell} (${pty.cwd})` : `${t("insp.terminal")} #${ref.ptyId}`,
        muted: Boolean(pty?.exited),
        badge: pty?.exited ? (
          <span className="text-2xs tabular-nums text-text-tertiary">
            {pty.exit_code !== null ? pty.exit_code : "×"}
          </span>
        ) : undefined,
      };
    }
    case "browser": {
      const mode = browserState?.control_mode;
      const dot =
        browserState?.active && mode === "waiting_for_user"
          ? "bg-warn animate-pulse"
          : browserState?.active && mode === "human"
            ? "bg-success"
            : browserState?.active
              ? "bg-brand animate-pulse"
              : null;
      return {
        icon: <GlobeIcon className="size-3.5 shrink-0" />,
        title: t("insp.browser"),
        tooltip: browserState?.url
          ? `${t("insp.browser")} · ${browserState.url}`
          : t("insp.browser"),
        badge: dot ? <span className={`size-1.5 shrink-0 rounded-full ${dot}`} /> : undefined,
      };
    }
    case "btw":
      return {
        icon: <MessagesSquareIcon className="size-3.5 shrink-0" />,
        title: t("insp.btw"),
        tooltip: t("insp.btw"),
        badge: btwBusy ? (
          <span className="size-1.5 animate-pulse rounded-full bg-brand" />
        ) : undefined,
      };
    case "jobs":
      return {
        icon: <ListTodoIcon className="size-3.5 shrink-0" />,
        title: t("job.title"),
        tooltip: t("job.title"),
        badge:
          jobsRunning > 0 ? (
            <span className="min-w-4 rounded-full bg-brand/15 px-1 text-center text-2xs leading-4 tabular-nums text-brand">
              {jobsRunning}
            </span>
          ) : undefined,
      };
    case "workflows":
      return {
        icon: <NetworkIcon className="size-3.5 shrink-0" />,
        title: t("wfr.nav_label"),
        tooltip: t("wfr.runs_title"),
        badge:
          workflowsActive > 0 ? (
            <span className="size-1.5 animate-pulse rounded-full bg-brand" />
          ) : undefined,
      };
    case "workflow": {
      const title = workflowRun?.title ?? workflowSummary?.title ?? ref.runId;
      const state = workflowRun?.status?.state ?? workflowSummary?.status?.state;
      const dot =
        state === "running" || state === "pending"
          ? "bg-brand animate-pulse"
          : state === "completed"
            ? "bg-success"
            : state === "errored"
              ? "bg-destructive"
              : null;
      return {
        icon: <NetworkIcon className="size-3.5 shrink-0" />,
        title,
        tooltip: `${t("wfr.nav_label")} · ${title}`,
        badge: dot ? <span className={`size-1.5 shrink-0 rounded-full ${dot}`} /> : undefined,
      };
    }
    case "agent": {
      const title = agentInfo?.title || agentViewTitle || ref.agentId;
      const status = agentInfo?.status;
      const dot =
        status === "running"
          ? "bg-brand animate-pulse"
          : status === "queued"
            ? "bg-warn"
            : status === "completed"
              ? "bg-success"
              : status === "failed"
                ? "bg-destructive"
                : null;
      return {
        icon: <BotIcon className="size-3.5 shrink-0" />,
        title,
        tooltip: title,
        badge: dot ? <span className={`size-1.5 shrink-0 rounded-full ${dot}`} /> : undefined,
      };
    }
  }
}

/** 渲染单个面板标签的正文视图。 */
export function TabContent({ sessionId, tab }: { sessionId: string; tab: PanelTab }) {
  const t = useT();
  const { ref } = tab;
  switch (ref.kind) {
    case "file":
      return (
        <FileTabView key={`${sessionId}:${tab.key}`} sessionId={sessionId} target={ref.target} />
      );
    case "diff":
      return <DiffTabView key={`${sessionId}:${tab.key}`} sessionId={sessionId} path={ref.path} />;
    case "changes":
      return <ChangesTabView key={sessionId} sessionId={sessionId} />;
    case "terminal":
      return (
        <Suspense
          fallback={<p className="px-4 py-6 text-xs text-text-tertiary">{t("insp.term_load")}</p>}
        >
          <TerminalTabView
            key={`${sessionId}:${ref.ptyId}`}
            sessionId={sessionId}
            ptyId={ref.ptyId}
          />
        </Suspense>
      );
    case "browser":
      return <BrowserPanel key={sessionId} sessionId={sessionId} />;
    case "btw":
      return <BtwTab key={sessionId} sessionId={sessionId} />;
    case "jobs":
      return <JobsPanel key={sessionId} sessionId={sessionId} />;
    case "workflows":
      return <WorkflowRunsPanel key={sessionId} sessionId={sessionId} />;
    case "workflow":
      return (
        <WorkflowRunTabView
          key={`${sessionId}:${ref.runId}`}
          sessionId={sessionId}
          runId={ref.runId}
        />
      );
    case "agent":
      return (
        <AgentTabView
          key={`${sessionId}:${ref.agentId}`}
          sessionId={sessionId}
          agentId={ref.agentId}
        />
      );
  }
}
