// Agent `image_gen` 专属内联视图：生成中骨架态、高清原图网格、灯箱/批注/画板、
// 路径与修订提示词展示，以及一键带入 Image Playground 继续精修。

import {
  CheckIcon,
  CopyIcon,
  DownloadIcon,
  ExternalLinkIcon,
  SparklesIcon,
  WandSparklesIcon,
} from "lucide-react";
import { useMemo, useState } from "react";
import { toast } from "sonner";
import { ImagePreview } from "@/components/chat/image-preview-dialog";
import { Button } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { parseLinkTarget } from "@/lib/file-target";
import { useT } from "@/lib/i18n";
import { imageSrc } from "@/lib/image-attachments";
import { useRefLookup } from "@/lib/ref-inspect";
import { navigate } from "@/lib/route";
import {
  type DetailLevel,
  type ImageGenParsedItem,
  type ImageGenParsedResult,
  parseArgs,
} from "@/lib/tool-view";
import type { ToolBlock } from "@/lib/transcript-model";
import { cn } from "@/lib/utils";
import { rawFileUrl } from "@/lib/web-api";
import { openFile } from "@/store/files";
import { PLAYGROUND_DRAFT_ID, useImagePlayground } from "@/store/image-playground";
import { useTranscript } from "@/store/transcript";

function basename(path: string): string {
  const clean = path.replace(/[\\/]+$/, "");
  return clean.split(/[\\/]/).pop() || "generated-image.png";
}

function modelShortName(modelId: string): string {
  const slash = modelId.indexOf("/");
  return slash >= 0 ? modelId.slice(slash + 1) : modelId;
}

function aspectClass(aspectRatio?: string): string {
  switch (aspectRatio) {
    case "16:9":
      return "aspect-video max-w-md";
    case "9:16":
      return "aspect-[9/16] max-w-[200px]";
    case "3:2":
      return "aspect-[3/2] max-w-md";
    case "2:3":
      return "aspect-[2/3] max-w-[240px]";
    case "4:3":
      return "aspect-[4/3] max-w-sm";
    case "3:4":
      return "aspect-[3/4] max-w-[260px]";
    default:
      return "aspect-square max-w-[280px]";
  }
}

/** 将 Agent 生成的图片连同原始 prompt 与模型一键送入 Image Playground 草稿态继续精修。 */
export async function openInImagePlayground(options: {
  src: string;
  filename: string;
  mimeType?: string;
  prompt?: string;
  model?: string;
}): Promise<void> {
  const response = await fetch(options.src);
  if (!response.ok) {
    throw new Error(`HTTP ${response.status}`);
  }
  const blob = await response.blob();
  const type = blob.type?.startsWith("image/") ? blob.type : (options.mimeType ?? "image/png");
  const file = new File([blob], options.filename, { type });

  const pg = useImagePlayground.getState();
  const prevUploads = pg.drafts[PLAYGROUND_DRAFT_ID]?.uploads ?? [];
  for (const up of prevUploads) {
    URL.revokeObjectURL(up.previewUrl);
  }
  pg.newSession();
  pg.updateDraft(PLAYGROUND_DRAFT_ID, (prev) => ({
    ...prev,
    prompt: options.prompt?.trim() ?? "",
    uploads: [],
    refImageIds: [],
  }));
  pg.addUploadFiles(PLAYGROUND_DRAFT_ID, [file]);
  if (options.model) {
    pg.setSelectedModel(options.model);
  }
  navigate("image");
}

function ImageGenRunningCard({
  prompt,
  aspectRatio,
  model,
}: {
  prompt: string;
  aspectRatio?: string;
  model?: string;
}) {
  const t = useT();
  return (
    <div className="space-y-2 rounded-xl bg-code p-3">
      <div
        className={cn(
          "flex w-full items-center justify-center rounded-lg bg-accent/55 motion-safe:animate-pulse",
          aspectClass(aspectRatio),
        )}
      >
        <div className="flex items-center gap-1.5 text-xs text-text-tertiary">
          <SparklesIcon className="size-3.5 text-brand" />
          <span>{t("ig.generating")}</span>
        </div>
      </div>
      {(prompt || model || aspectRatio) && (
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-2xs text-text-tertiary">
          {prompt && <span className="line-clamp-2 text-xs text-muted-foreground">{prompt}</span>}
          {aspectRatio && aspectRatio !== "auto" && (
            <span className="font-mono">{aspectRatio}</span>
          )}
          {model && <span className="font-mono">{modelShortName(model)}</span>}
        </div>
      )}
    </div>
  );
}

function ImageGenTile({
  sessionId,
  toolCallId,
  index,
  item,
  resolvedPath,
  fallbackSrc,
  prompt,
  model,
  showRevisedDefault,
}: {
  sessionId: string | undefined;
  toolCallId: string;
  index: number;
  item: ImageGenParsedItem;
  resolvedPath?: string;
  fallbackSrc?: string;
  prompt: string;
  model: string;
  showRevisedDefault: boolean;
}) {
  const t = useT();
  const [copied, setCopied] = useState(false);
  const [openingPg, setOpeningPg] = useState(false);
  const [showRevised, setShowRevised] = useState(showRevisedDefault);
  const [rawFailed, setRawFailed] = useState(false);

  const fileUrl = resolvedPath && !rawFailed ? rawFileUrl(resolvedPath) : undefined;
  const downloadUrl = resolvedPath ? rawFileUrl(resolvedPath, true) : fallbackSrc;
  const displaySrc = fileUrl ?? fallbackSrc;
  const name = basename(item.target);
  const commentTarget = sessionId
    ? {
        draftKey: sessionId,
        origin: `image-gen:${toolCallId}:${index}`,
        name: item.target,
      }
    : undefined;

  const openFileTab = () => {
    if (!sessionId) return;
    const cwd = useTranscript.getState().bySession[sessionId]?.info.cwd ?? "";
    const parsed = parseLinkTarget(item.target, cwd);
    if (parsed) {
      openFile(sessionId, parsed.target, { pin: true });
    }
  };

  const handleCopyPath = () => {
    void navigator.clipboard.writeText(item.target);
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1200);
  };

  const handleOpenPlayground = () => {
    if (!displaySrc || openingPg) return;
    setOpeningPg(true);
    void openInImagePlayground({
      src: displaySrc,
      filename: name,
      mimeType: item.mimeType,
      prompt: item.revisedPrompt || prompt,
      model,
    })
      .catch((error) => {
        toast.error(
          t("ig.open_playground_failed", {
            error: error instanceof Error ? error.message : String(error),
          }),
        );
      })
      .finally(() => setOpeningPg(false));
  };

  const metaParts: string[] = [];
  if (item.dimensions) metaParts.push(item.dimensions);
  if (item.size) metaParts.push(item.size);
  if (model) metaParts.push(modelShortName(model));

  return (
    <div className="space-y-2 rounded-xl bg-code p-2.5">
      {displaySrc ? (
        <ImagePreview
          src={displaySrc}
          alt={prompt || name}
          title={name}
          placement="inline"
          commentTarget={commentTarget}
        >
          {(preview) => (
            <button
              type="button"
              aria-label={t("th.image_preview")}
              onClick={preview}
              className="block max-w-full cursor-zoom-in overflow-hidden rounded-lg bg-background/40"
            >
              <img
                src={displaySrc}
                alt={prompt || name}
                loading="lazy"
                decoding="async"
                className="block h-auto max-h-[60dvh] w-auto max-w-full object-contain"
                onError={() => {
                  if (fileUrl) setRawFailed(true);
                }}
              />
            </button>
          )}
        </ImagePreview>
      ) : (
        <div className="flex h-36 items-center justify-center rounded-lg bg-accent/40 text-xs text-text-tertiary">
          {t("common.loading")}
        </div>
      )}

      <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
        <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 text-2xs text-text-tertiary">
          {sessionId ? (
            <button
              type="button"
              onClick={openFileTab}
              title={item.target}
              className="inline-flex max-w-[16rem] items-center gap-1 truncate font-mono text-muted-foreground transition-colors hover:text-foreground"
            >
              <span className="truncate">{item.target}</span>
              <ExternalLinkIcon className="size-3 shrink-0 opacity-60" />
            </button>
          ) : (
            <span className="max-w-[16rem] truncate font-mono text-muted-foreground">
              {item.target}
            </span>
          )}
          {metaParts.length > 0 && <span className="font-mono">{metaParts.join(" · ")}</span>}
        </div>

        <div className="flex items-center gap-1">
          {item.revisedPrompt && (
            <Button
              type="button"
              variant="ghost"
              size="xs"
              className="h-6 px-1.5 text-2xs text-text-tertiary hover:text-foreground"
              onClick={() => setShowRevised((prev) => !prev)}
            >
              {showRevised ? t("ig.hide_prompt") : t("ig.show_prompt")}
            </Button>
          )}
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={!displaySrc || openingPg}
                className="h-6 gap-1 px-1.5 text-2xs text-muted-foreground hover:text-foreground"
                onClick={handleOpenPlayground}
              >
                <WandSparklesIcon className="size-3.5" />
                <span>Playground</span>
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t("ig.open_playground")}</TooltipContent>
          </Tooltip>
          {downloadUrl && (
            <Tooltip>
              <TooltipTrigger asChild>
                <a
                  href={downloadUrl}
                  download={name}
                  aria-label={t("ig.download")}
                  className="inline-flex size-6 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground"
                >
                  <DownloadIcon className="size-3.5" />
                </a>
              </TooltipTrigger>
              <TooltipContent>{t("ig.download")}</TooltipContent>
            </Tooltip>
          )}
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="icon-xs"
                aria-label={t("ig.copy_path")}
                className="size-6 text-text-tertiary hover:text-foreground"
                onClick={handleCopyPath}
              >
                {copied ? (
                  <CheckIcon className="size-3.5 text-success" />
                ) : (
                  <CopyIcon className="size-3.5" />
                )}
              </Button>
            </TooltipTrigger>
            <TooltipContent>{copied ? t("ig.copied") : t("ig.copy_path")}</TooltipContent>
          </Tooltip>
        </div>
      </div>

      {item.revisedPrompt && showRevised && (
        <div className="border-t border-border-subtle pt-1.5 text-xs text-muted-foreground">
          <span className="mr-1.5 font-mono text-2xs text-text-tertiary">
            {t("ig.revised_prompt")}
          </span>
          <span>{item.revisedPrompt}</span>
        </div>
      )}
    </div>
  );
}

export function ImageGenCard({
  tool,
  parsed,
  level,
  sessionId,
}: {
  tool: ToolBlock;
  parsed: ImageGenParsedResult | null;
  level: DetailLevel;
  sessionId?: string;
}) {
  const args = useMemo(() => parseArgs(tool.arguments), [tool.arguments]);
  const prompt = typeof args.prompt === "string" ? args.prompt.trim() : "";
  const aspectRatio = typeof args.aspect_ratio === "string" ? args.aspect_ratio : undefined;
  const argModel = typeof args.model === "string" ? args.model : undefined;
  const running =
    tool.status === "running" || tool.status === "generating" || tool.status === "queued";

  const resourceUris = useMemo(
    () =>
      (parsed?.images ?? [])
        .map((item) => item.target)
        .filter((target) => target.startsWith("artifact://")),
    [parsed],
  );
  const inspectSessionId = sessionId && sessionId !== "draft-session" ? sessionId : null;
  const lookup = useRefLookup(inspectSessionId, resourceUris);

  const cwd = useTranscript((state) =>
    sessionId ? state.bySession[sessionId]?.info.cwd : undefined,
  );

  if (running && !parsed) {
    return <ImageGenRunningCard prompt={prompt} aspectRatio={aspectRatio} model={argModel} />;
  }

  if (!parsed || parsed.images.length === 0) {
    return null;
  }

  const gridClass =
    parsed.images.length > 1 ? "grid grid-cols-1 gap-2 sm:grid-cols-2" : "space-y-2";

  return (
    <div className={gridClass}>
      {parsed.images.map((item, index) => {
        let resolvedPath: string | undefined;
        if (item.target.startsWith("artifact://")) {
          const state = lookup(item.target);
          if (state.status === "valid" && state.info.detail) {
            resolvedPath = state.info.detail;
          }
        } else if (item.target) {
          const link = parseLinkTarget(item.target, cwd ?? "");
          if (link?.target.kind === "fs") {
            resolvedPath = link.target.path;
          }
        }
        const fallbackImage = tool.images[index];
        const fallbackSrc = fallbackImage ? imageSrc(fallbackImage) : undefined;
        return (
          <ImageGenTile
            key={item.target}
            sessionId={sessionId}
            toolCallId={tool.toolCallId}
            index={index}
            item={item}
            resolvedPath={resolvedPath}
            fallbackSrc={fallbackSrc}
            prompt={prompt}
            model={parsed.model}
            showRevisedDefault={level === "full"}
          />
        );
      })}
    </div>
  );
}
