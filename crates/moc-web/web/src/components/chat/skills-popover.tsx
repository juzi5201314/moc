// Skills 二级视图：统一返回顶栏 + 通栏无框搜索条 + 整行可点卡片，点击在文件面板打开 SKILL.md。

import {
  ArrowUpRightIcon,
  ChevronLeftIcon,
  Loader2Icon,
  RefreshCwIcon,
  SearchIcon,
  XIcon,
} from "lucide-react";
import { useMemo, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { Badge } from "@/components/ui/badge";
import { formatTokenDelta } from "@/lib/format";
import { useT } from "@/lib/i18n";
import type { FetchState } from "@/lib/use-fetch";
import type { SkillsListResult } from "@/protocol/types";
import { openFile } from "@/store/files";

/** 把 core 下发的长路径来源提炼成紧凑短标签；完整来源仍保留在 tooltip 与搜索字段中。 */
function compactSkillSource(source: string): string {
  if (source.startsWith("project .moc/skills")) return "project · .moc";
  if (source.startsWith("project .agents/skills")) return "project · .agents";
  if (source.startsWith("configured dirs")) return "configured";
  if (source === "user .moc/skills") return "user";
  if (source === "global .agents/skills") return "global";
  return source;
}

export function SkillsPanel({
  sessionId,
  state,
  onBack,
  onClose,
}: {
  sessionId: string;
  state: FetchState<SkillsListResult>;
  onBack: () => void;
  onClose: () => void;
}) {
  const t = useT();
  const [query, setQuery] = useState("");

  const allSkills = state.data?.skills ?? [];
  const loadedCount = useMemo(() => allSkills.filter((skill) => skill.loaded).length, [allSkills]);
  const skills = useMemo(() => {
    const search = query.trim().toLocaleLowerCase();
    return allSkills
      .filter(
        (skill) =>
          !search ||
          `${skill.name} ${skill.description} ${skill.source} ${skill.compression?.summary ?? ""}`
            .toLocaleLowerCase()
            .includes(search),
      )
      .sort(
        (left, right) =>
          Number(right.loaded) - Number(left.loaded) || left.name.localeCompare(right.name),
      );
  }, [allSkills, query]);

  const countMeta = state.data
    ? loadedCount > 0
      ? `${loadedCount}/${allSkills.length}`
      : `${allSkills.length}`
    : null;

  return (
    <div className="flex max-h-[min(70vh,var(--radix-popover-content-available-height))] flex-col">
      <div className="flex h-10 shrink-0 items-center gap-1.5 border-b border-border-subtle px-2.5">
        <button
          type="button"
          onClick={onBack}
          aria-label={t("common.back")}
          title={t("common.back")}
          className="flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
        >
          <ChevronLeftIcon className="size-3.5" />
        </button>
        <span className="text-ui font-medium text-foreground">Skills</span>
        {countMeta !== null && (
          <span className="font-mono text-2xs tabular-nums text-text-tertiary">{countMeta}</span>
        )}
        <div className="ml-auto flex items-center">
          <IconButton
            label={t("it.refresh")}
            size="xs"
            disabled={state.loading}
            onClick={state.reload}
          >
            {state.loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          </IconButton>
        </div>
      </div>

      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border-subtle px-3">
        <SearchIcon className="size-3.5 shrink-0 text-text-tertiary" aria-hidden="true" />
        <input
          type="text"
          // biome-ignore lint/a11y/noAutofocus: 切入 Skills 视图直接可键入过滤
          autoFocus
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          aria-label={t("pop.skills_search")}
          placeholder={t("pop.skills_search")}
          className="h-full min-w-0 flex-1 bg-transparent text-ui text-foreground outline-none placeholder:text-text-tertiary"
        />
        {query && (
          <button
            type="button"
            onClick={() => setQuery("")}
            aria-label={t("common.clear")}
            className="flex size-5 shrink-0 items-center justify-center rounded text-text-tertiary transition-colors hover:bg-accent hover:text-foreground"
          >
            <XIcon className="size-3.5" />
          </button>
        )}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto p-1.5">
        {state.error ? (
          <p className="break-words px-3 py-8 text-center text-xs text-destructive">
            {state.error}
          </p>
        ) : !state.data ? (
          <p className="px-3 py-8 text-center text-xs text-text-tertiary">
            {t("pop.skills_loading")}
          </p>
        ) : skills.length === 0 ? (
          <p className="px-3 py-8 text-center text-xs text-text-tertiary">
            {t(query ? "pop.skills_no_match" : "pop.skills_empty")}
          </p>
        ) : (
          <ul className="space-y-0.5">
            {skills.map((skill) => (
              <li key={skill.name}>
                <button
                  type="button"
                  title={`${skill.source}\n${skill.path}`}
                  onClick={() => {
                    openFile(
                      sessionId,
                      sessionId === "draft-session"
                        ? { kind: "fs", path: skill.path }
                        : { kind: "resource", uri: `skill://${skill.name}/SKILL.md` },
                    );
                    onClose();
                  }}
                  className="group flex w-full flex-col gap-1 rounded-lg px-2.5 py-2 text-left transition-colors hover:bg-surface-hover"
                >
                  <span className="flex w-full min-w-0 items-center gap-1.5">
                    <span className="min-w-0 truncate font-mono text-ui font-medium text-foreground">
                      {skill.name}
                    </span>
                    {skill.compression && (
                      <Badge variant="secondary" className="tabular-nums">
                        {formatTokenDelta(
                          skill.compression.tokens_before,
                          skill.compression.tokens_after,
                        )}{" "}
                        toks
                      </Badge>
                    )}
                    {skill.loaded && <Badge variant="brand">{t("pop.skills_loaded")}</Badge>}
                    {!skill.model_invocable && (
                      <Badge variant="secondary">{t("pop.skills_manual")}</Badge>
                    )}
                    <span className="ml-auto min-w-0 max-w-1/3 truncate text-2xs text-text-tertiary">
                      {compactSkillSource(skill.source)}
                    </span>
                    <ArrowUpRightIcon
                      className="size-3 shrink-0 text-text-tertiary opacity-0 transition-opacity group-hover:opacity-100"
                      aria-hidden="true"
                    />
                  </span>
                  <span className="line-clamp-2 text-xs leading-5 text-muted-foreground">
                    {skill.compression?.summary ?? skill.description}
                  </span>
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
