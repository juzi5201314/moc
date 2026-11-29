// Ctrl+P 快速打开工作区文件：复用 CommandDialog 与 resource/complete 模糊搜索。
// 空查询时优先展示当前会话修改过的文件、已打开文件和缓存目录中的文件。

import { useEffect, useMemo, useState } from "react";
import { Kbd } from "@/components/common/icon-button";
import { relativeToCwd } from "@/components/panels/diff-file";
import { aggregateSessionDiffs } from "@/components/panels/diff-panel";
import {
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import { FileTypeIcon } from "@/lib/file-icon";
import { useT } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { ResourceCandidate } from "@/protocol/types";
import { openFile, useFiles } from "@/store/files";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";

type FileOption = {
  path: string;
  rel: string;
  name: string;
  dir: string;
  tag?: string;
};

function makeOption(path: string, cwd: string | undefined, tag?: string): FileOption {
  const rel = relativeToCwd(path, cwd);
  const slash = Math.max(rel.lastIndexOf("/"), rel.lastIndexOf("\\"));
  return {
    path,
    rel,
    name: slash >= 0 ? rel.slice(slash + 1) : rel,
    dir: slash >= 0 ? rel.slice(0, slash) : "",
    tag,
  };
}

function joinPath(cwd: string | undefined, raw: string): string {
  if (!cwd || raw.startsWith("/") || /^[a-zA-Z]:[\\/]/.test(raw) || raw.includes("://")) {
    return raw;
  }
  return `${cwd.replace(/[\\/]+$/, "")}/${raw}`;
}

export function QuickOpenDialog({ sessionId }: { sessionId: string }) {
  const t = useT();
  const open = useUi((state) => state.quickOpen);
  const isDraft = sessionId === "draft-session";
  const draft = useSessions((state) => state.draftSession);
  const cwd = useTranscript((state) =>
    isDraft ? draft?.cwd : state.bySession[sessionId]?.info.cwd,
  );
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const nodes = useFiles((state) => state.bySession[sessionId]?.nodes);
  const panel = usePanel((state) => selectSessionPanel(state, sessionId));

  const [query, setQuery] = useState("");
  const [remote, setRemote] = useState<ResourceCandidate[]>([]);

  useEffect(() => {
    if (!open || isDraft) return;
    const needle = query.trim();
    if (!needle) {
      setRemote([]);
      return;
    }
    let alive = true;
    const timer = window.setTimeout(() => {
      void rpc
        .call<{ candidates: ResourceCandidate[] }>("resource/complete", {
          session_id: sessionId,
          prefix: needle,
          kind: "file",
        })
        .then((res) => {
          if (alive) setRemote(res.candidates ?? []);
        })
        .catch(() => {
          if (alive) setRemote([]);
        });
    }, 100);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [open, isDraft, sessionId, query]);

  const items = useMemo<FileOption[]>(() => {
    const needle = query.trim().toLowerCase();
    const seen = new Set<string>();
    const out: FileOption[] = [];
    const push = (opt: FileOption) => {
      if (seen.has(opt.path)) return;
      if (needle && !opt.rel.toLowerCase().includes(needle)) return;
      seen.add(opt.path);
      out.push(opt);
    };

    // 1. 远端模糊匹配优先
    for (const cand of remote) {
      if (cand.kind === "dir") continue;
      const raw = cand.uri.startsWith("@") ? cand.uri.slice(1) : cand.uri;
      const full = joinPath(cwd, raw);
      push(makeOption(full, cwd));
    }

    // 2. 当前已打开的文件标签
    for (const gid of ["primary", "secondary"] as const) {
      for (const tab of panel.groups[gid].tabs) {
        if (tab.ref.kind === "file" && tab.ref.target.kind === "fs") {
          push(makeOption(tab.ref.target.path, cwd, t("panel.tag_open")));
        }
      }
    }

    // 3. 当前会话修改过的文件
    for (const file of aggregateSessionDiffs(diffs)) {
      if (!file.path.includes("://")) {
        push(makeOption(file.path, cwd, t("panel.tag_changed")));
      }
    }

    // 4. 已加载目录树里的工作区文件
    for (const node of Object.values(nodes ?? {})) {
      for (const child of node.children ?? []) {
        if (child.kind === "file" && !child.key.includes("://")) {
          push(makeOption(child.key, cwd));
        }
      }
    }

    return out.slice(0, 60);
  }, [query, remote, cwd, panel, diffs, nodes, t]);

  const select = (option: FileOption) => {
    useUi.getState().set({ quickOpen: false });
    setQuery("");
    openFile(
      sessionId,
      option.path.includes("://")
        ? { kind: "resource", uri: option.path }
        : { kind: "fs", path: option.path },
    );
  };

  return (
    <CommandDialog
      open={open}
      onOpenChange={(next) => {
        useUi.getState().set({ quickOpen: next });
        if (!next) {
          setQuery("");
          setRemote([]);
        }
      }}
      title={t("nt.quick_open")}
      description={t("nt.quick_open_hint")}
      showCloseButton={false}
      className="top-[18%] translate-y-0 gap-0 rounded-2xl sm:max-w-[540px]"
      commandProps={{ shouldFilter: false }}
    >
      <CommandInput placeholder={t("panel.quick_open_ph")} value={query} onValueChange={setQuery} />
      <CommandList className="max-h-[min(380px,56vh)] px-1.5 pb-1.5">
        <CommandEmpty className="py-10 text-center text-sm text-text-tertiary">
          {t("nt.empty")}
        </CommandEmpty>
        {items.length > 0 && (
          <CommandGroup heading={t("insp.files")}>
            {items.map((option) => (
              <CommandItem
                key={option.path}
                value={option.path}
                onSelect={() => select(option)}
                className="flex h-9 items-center gap-2 rounded-lg px-2.5 text-ui"
              >
                <FileTypeIcon name={option.name} className="size-4 shrink-0" />
                <span className="shrink-0 text-foreground">{option.name}</span>
                {option.dir && (
                  <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary">
                    {option.dir}
                  </span>
                )}
                {option.tag && (
                  <span className="ml-auto shrink-0 rounded bg-accent px-1.5 py-0.5 text-2xs text-muted-foreground">
                    {option.tag}
                  </span>
                )}
              </CommandItem>
            ))}
          </CommandGroup>
        )}
      </CommandList>
      <div className="flex h-9 shrink-0 items-center gap-4 border-t border-border-subtle px-4 text-2xs text-text-tertiary">
        <span className="flex items-center gap-1.5">
          <Kbd>↑↓</Kbd>
          {t("pal.nav")}
        </span>
        <span className="flex items-center gap-1.5">
          <Kbd>↵</Kbd>
          {t("pal.select")}
        </span>
        <span className="flex items-center gap-1.5">
          <Kbd>Esc</Kbd>
          {t("pal.close")}
        </span>
      </div>
    </CommandDialog>
  );
}
