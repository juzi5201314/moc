// 会话面向用户产物（Plans 与 artifact://artifacts|widgets|sketches|images）的统一加载与展示投影。
// 供「+」上下文菜单、Overview Panel 与聊天引用共用，屏蔽内部 URI 协议与 outputs/jobs/history 等运行副产物。

import {
  type ArtifactSubtype,
  classifyArtifact,
  collectSessionArtifactTitles,
  resolveArtifactTitle,
} from "@/lib/artifacts";
import type { MsgKey } from "@/lib/i18n";
import { PLAN_STATUS_META } from "@/lib/plan-annotation";
import type { Block } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { PlanInfo, ResourceListEntry, ResourceListResult } from "@/protocol/types";
import { useComposer } from "@/store/composer";
import { requestComposerFocus } from "@/store/ui";

export type RawResourceArtifact = {
  uri: string;
  name: string;
  title?: string | null;
  kind: "widget" | "sketch" | "artifact";
  modifiedMs?: number | null;
};

export type SessionArtifactItem = {
  key: string;
  uri: string;
  label: string;
  kind: "plan" | "widget" | "sketch" | "artifact";
  subtype?: ArtifactSubtype;
  meta?: string;
};

type Translate = (key: MsgKey) => string;

export function artifactSubtypeLabel(subtype: ArtifactSubtype, t: Translate): string {
  switch (subtype) {
    case "doc":
      return t("ov.artifact_doc");
    case "image":
      return t("ov.artifact_image");
    case "data":
      return t("ov.artifact_data");
    case "code":
      return t("ov.artifact_code");
    case "other":
      return t("ov.artifact");
  }
}

/** 仅列举面向用户的 4 类会话交付物目录（不含 outputs / jobs / browser）。 */
export async function fetchSessionUserArtifacts(sessionId: string): Promise<RawResourceArtifact[]> {
  const [artList, widgetList, sketchList, imageList] = await Promise.all([
    rpc
      .call<ResourceListResult>("resource/list", {
        session_id: sessionId,
        uri: "artifact://artifacts",
      })
      .catch(() => null),
    rpc
      .call<ResourceListResult>("resource/list", {
        session_id: sessionId,
        uri: "artifact://widgets",
      })
      .catch(() => null),
    rpc
      .call<ResourceListResult>("resource/list", {
        session_id: sessionId,
        uri: "artifact://sketches",
      })
      .catch(() => null),
    rpc
      .call<ResourceListResult>("resource/list", {
        session_id: sessionId,
        uri: "artifact://images",
      })
      .catch(() => null),
  ]);

  const out: RawResourceArtifact[] = [];
  const push = (
    entries: ResourceListEntry[] | undefined,
    kind: "artifact" | "widget" | "sketch",
  ) => {
    for (const entry of entries ?? []) {
      if (entry.kind !== "file") continue;
      out.push({
        uri: entry.uri,
        name: entry.name,
        title: entry.title,
        kind,
        modifiedMs: entry.modified_ms,
      });
    }
  };
  push(artList?.entries, "artifact");
  push(widgetList?.entries, "widget");
  push(sketchList?.entries, "sketch");
  push(imageList?.entries, "artifact");
  return out;
}

/** 列举磁盘上的计划文件（补充不在当前视图快照中的计划，例如历史计划）。 */
export async function fetchSessionPlanFiles(sessionId: string): Promise<ResourceListEntry[]> {
  const result = await rpc
    .call<ResourceListResult>("resource/list", {
      session_id: sessionId,
      uri: "local://",
    })
    .catch(() => null);
  return (result?.entries ?? []).filter((entry) => entry.kind === "file");
}

/** 合并会话视图里的结构化计划与磁盘计划文件，优先展示自然语言标题与审阅状态。 */
export function buildSessionPlans(
  plans: readonly PlanInfo[] | undefined,
  planFiles: readonly ResourceListEntry[] | undefined,
  t: Translate,
): SessionArtifactItem[] {
  const out: SessionArtifactItem[] = [];
  const seen = new Set<string>();
  const sorted = [...(plans ?? [])].sort((a, b) => {
    const rankDiff = PLAN_STATUS_META[a.status].rank - PLAN_STATUS_META[b.status].rank;
    if (rankDiff !== 0) return rankDiff;
    return (b.version ?? 0) - (a.version ?? 0);
  });
  for (const plan of sorted) {
    seen.add(plan.path);
    out.push({
      key: `plan:${plan.plan_id}`,
      uri: plan.path,
      label: resolveArtifactTitle({
        uri: plan.path,
        name: `${plan.plan_id}.md`,
        kind: "plan",
        planTitle: plan.title,
      }),
      kind: "plan",
      meta: t(PLAN_STATUS_META[plan.status].shortLabel),
    });
  }
  const extraFiles = [...(planFiles ?? [])]
    .filter((entry) => !seen.has(entry.uri))
    .sort((a, b) => (b.modified_ms ?? 0) - (a.modified_ms ?? 0) || a.name.localeCompare(b.name));
  for (const entry of extraFiles) {
    out.push({
      key: entry.uri,
      uri: entry.uri,
      label: resolveArtifactTitle({
        uri: entry.uri,
        name: entry.name,
        kind: "plan",
        backendTitle: entry.title,
      }),
      kind: "plan",
    });
  }
  return out;
}

/** 将面向用户的会话交付物投影为带自然语言标题和类型标签的有序列表（最近修改优先）。 */
export function buildSessionArtifacts(
  entries: readonly RawResourceArtifact[],
  blocks: readonly Block[] | undefined,
  t: Translate,
): SessionArtifactItem[] {
  const titles = collectSessionArtifactTitles(blocks);
  return [...entries]
    .map((entry) => {
      const subtype = entry.kind === "artifact" ? classifyArtifact(entry.name) : undefined;
      const label = resolveArtifactTitle({
        uri: entry.uri,
        name: entry.name,
        kind: entry.kind,
        backendTitle: entry.title,
        widgetFenceTitle:
          entry.kind === "widget"
            ? titles.widgetTitles.get(entry.uri)
            : entry.kind === "sketch"
              ? titles.sketchTitles.get(entry.uri)
              : undefined,
        linkLabel: titles.linkLabels.get(entry.uri),
      });
      return { entry, subtype, label };
    })
    .sort((a, b) => {
      const timeDiff = (b.entry.modifiedMs ?? 0) - (a.entry.modifiedMs ?? 0);
      if (timeDiff !== 0) return timeDiff;
      return a.label.localeCompare(b.label);
    })
    .map(({ entry, subtype, label }) => ({
      key: entry.uri,
      uri: entry.uri,
      label,
      kind: entry.kind,
      subtype,
      meta:
        entry.kind === "widget"
          ? t("ov.widget")
          : entry.kind === "sketch"
            ? t("ov.sketch")
            : artifactSubtypeLabel(subtype ?? "other", t),
    }));
}

/**
 * 为输入框与用户消息里的 `RefChip` 推导悬停详情：
 * - `@路径` 保留真实工作区路径；
 * - `skill://` / `tool://` 保留服务端返回的说明文案；
 * - `local://` / `artifact://` / `history://` 展示紧凑 URI，不向用户暴露 `~/.moc/sessions/...` 内部磁盘路径。
 */
export function formatResourceChipDetail(
  token: string,
  info: { kind: string; detail?: string | null },
): string | undefined {
  if (token.startsWith("@") || info.kind === "skill" || info.kind === "tool") {
    return info.detail ?? token;
  }
  return token;
}

/** 向指定会话输入框末尾追加一个具体引用 token，并自动补空白与聚焦输入框。 */
export function appendComposerReference(sessionId: string, token: string): void {
  const composer = useComposer.getState();
  const draft = composer.drafts[sessionId]?.text ?? "";
  const sep = draft.length > 0 && !/\s$/.test(draft) ? " " : "";
  composer.setText(sessionId, `${draft}${sep}${token} `);
  requestComposerFocus();
}
