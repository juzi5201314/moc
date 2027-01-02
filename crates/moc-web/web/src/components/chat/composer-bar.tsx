import { usePersonal } from "@/store/personal-browser";
import { sendPersonal } from "@/store/personal-send";
import { BrowserSource, PersonalAttachments, PersonalDialog } from "./personal-browser";
// 输入区：多行输入 + 斜杠命令 / 资源 URI 补全 + `!` 手动命令 + 图片与文件（选择 / 粘贴 / 拖放 /
// 服务端选取）+ 权限、引擎、计划、模型与上下文占用；运行中回车按偏好插队或中断，Ctrl+Enter 排队。
// 有效引用（命令、`@` 路径、资源 URI、`#N` 图片、`#name` 文件）在输入框里渲染成整体控件。

import type { EditorView } from "@codemirror/view";
import {
  ArrowRightIcon,
  ArrowUpIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  EyeIcon,
  ListPlusIcon,
  Loader2Icon,
  LockIcon,
  MicIcon,
  MicOffIcon,
  PauseIcon,
  PenToolIcon,
  PlayIcon,
  SquareIcon,
  Trash2Icon,
  TriangleAlertIcon,
  XIcon,
} from "lucide-react";
import { nanoid } from "nanoid";
import {
  type DragEvent,
  lazy,
  memo,
  Suspense,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import {
  Attachment,
  AttachmentInfo,
  AttachmentPreview,
  AttachmentRemove,
  Attachments,
} from "@/components/ai-elements/attachments";
import { ImageCommentChip } from "@/components/chat/image-comments";
import { ImagePreview } from "@/components/chat/image-preview-dialog";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel, useFrozenValue } from "@/components/common/motion";
import type { SketchResult } from "@/components/sketch/types";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { ButtonGroup } from "@/components/ui/button-group";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { Popover, PopoverAnchor, PopoverContent } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { artifactKindOf, basenameOfUri, resolveArtifactTitle } from "@/lib/artifacts";
import {
  applySlashCommandPrefix,
  buildCommandEntries,
  buildSubmenuItems,
  type CommandContext,
  commandAcceptsBody,
  findSlashTrigger,
  firstEnabledIndex,
  firstEnabledOptionIndex,
  isDraftPreservingInstantCommand,
  isDraftPreservingSubAction,
  parseCommandChip,
  resolveCommandInvocation,
  resolveStage2,
  type SubmenuAction,
  stepEnabledIndex,
  stepEnabledOptionIndex,
  stripTriggerFromDraft,
} from "@/lib/command-params";
import { FileTypeIcon, RefKindIcon } from "@/lib/file-icon";
import { type MsgKey, useT } from "@/lib/i18n";
import { imageDataUrl, imageSrc, readImage } from "@/lib/image-attachments";
import {
  COMPACT_CURRENT_MODEL,
  formatModelLabel,
  isCompleteModelSelector,
  leadSelector,
  parseSelector,
} from "@/lib/models";
import {
  createPaste,
  expandPastes,
  isLargePaste,
  pasteSpans,
  pasteToken,
  type TextPaste,
} from "@/lib/pastes";
import { pickConfirmPlan } from "@/lib/plan-annotation";
import { useRefInfo } from "@/lib/ref-inspect";
import { insertToken, remapFileRefs, remapImageRefs, scanRefs, uniqueRefName } from "@/lib/refs";
import { formatResourceChipDetail } from "@/lib/session-artifacts";
import { persistSketchSnapshot } from "@/lib/sketch-actions";
import { shouldAutoPersistSketch } from "@/lib/sketch-uri";
import { fromMeta, runSlash, type SlashCommand } from "@/lib/slash";
import { isCompacting, recoverableSwarm } from "@/lib/transcript-model";
import { useTouchInput } from "@/lib/use-narrow";
import { cn, formatBytes } from "@/lib/utils";
import { uploadSessionFile } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import type {
  AskParams,
  AskQuestion,
  ImageSource,
  ModelInfo,
  PluginInfo,
  ResourceCandidate,
  SteerResult,
} from "@/protocol/types";
import { retrySession, runBash, sendPrompt } from "@/store/actions";
import {
  buildAskResult,
  defaultAskHighlight,
  EMPTY_ASK_STATE,
  firstUnansweredIndex,
  hasAskDraftContent,
  hasUploadingAskFiles,
  isQuestionAnswered,
  useAsk,
} from "@/store/ask";
import {
  absorbRefs,
  askDraftKey,
  type Attachment as ComposerAttachment,
  type ComposerFile,
  imageBase,
  type PendingItem,
  rebaseDraftImages,
  retainDraftImages,
  splitDraftImages,
  stashSubmittedDraft,
  toInput,
  useComposer,
} from "@/store/composer";
import { selectCommands, selectFeatures, selectModels, useConnection } from "@/store/connection";
import { useFiles } from "@/store/files";
import {
  browseInputHistory,
  cancelInputHistory,
  draftBeforePreview,
  recordInputHistory,
} from "@/store/input-history";
import { reacquire } from "@/store/lifecycle";
import { useMcp } from "@/store/mcp";
import { draftPermission as effectivePermission, usePermissionOptions } from "@/store/permissions";
import { usePrefs } from "@/store/prefs";
import {
  draftFromPrompt,
  enqueue,
  manage,
  move,
  promptParts,
  steeringAccepted,
  supported,
  useQueue,
} from "@/store/queue";
import { useSessions } from "@/store/sessions";
import { openSketch } from "@/store/sketch";
import { useSubscriptions } from "@/store/subscriptions";
import { requestThreadFollow } from "@/store/thread-scroll";
import { resolveAsk, useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { useWorktrees } from "@/store/worktrees";
import { AddContextMenu } from "./add-context-menu";
import { BoostAbandon, boostLabel } from "./boost-controls";
import { CommandChipEditor } from "./command-chip-editor";
import { CommandArgMenu, CommandMenu, CommandParamHint } from "./command-menu";
import type { ComposerEditorHandle, EditorChip } from "./composer-editor";
import { handleInputHistory, LazyComposerEditor } from "./composer-editor-lazy";
import { COMPOSER_ACTIONS, COMPOSER_TOOLBAR, ComposerDock } from "./composer-layout";
import {
  ComposerStatus,
  ContextRing,
  PendingList,
  PlanToggle,
  SessionOptions,
  ShellModeNotice,
  type Suggestion,
  SuggestionMenu,
} from "./composer-parts";
import { GrillBar } from "./grill-bar";
import { MediaPreview } from "./media-preview";
import { ModelPicker, PickerPanel } from "./model-select-popover";

import { PastePreviews } from "./paste-previews";
import { useDictation } from "./use-dictation";

const LazyAskTray = lazy(() =>
  import("./ask-panel").then((module) => ({ default: module.AskTray })),
);

const EMPTY_PASTES: TextPaste[] = [];
const EMPTY_PENDING: PendingItem[] = [];
const EMPTY_FILES: ComposerFile[] = [];
const EMPTY_ASKS: AskParams[] = [];
const EMPTY_IMAGES: ComposerAttachment[] = [];
const EMPTY_RESOURCES: ResourceCandidate[] = [];
const EMPTY_SUGGESTIONS: Suggestion[] = [];
const MAX_HEIGHT = 320;
const ASK_EDITOR_MAX_HEIGHT = 180;
/** 与服务端 `/uploads` 的体积上限一致。 */
const UPLOAD_MAX_BYTES = 512 * 1024 * 1024;
/** 与 `moc-llm` 可解码的图片格式对齐；svg/avif/heic 等按普通文件上传，不走内联图片。 */
const SUPPORTED_IMAGE_MIME_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
  "image/bmp",
]);

function isSupportedImageFile(file: File): boolean {
  const mime = file.type.split(";")[0]?.trim().toLowerCase();
  return Boolean(mime && SUPPORTED_IMAGE_MIME_TYPES.has(mime));
}
/** 输入框内复制时随文本带上的引用载荷：图片与文件附件，粘贴到任意输入框都指向原内容。 */
const REFS_MIME = "application/x-moc-refs";
type RefsPayload = {
  text: string;
  images: ComposerAttachment[];
  files: ComposerFile[];
  pastes?: TextPaste[];
};

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function DraftImage({
  draftKey,
  image,
  index,
  acceptsImages,
  onAnnotate,
}: {
  draftKey: string;
  image: ComposerAttachment;
  index: number;
  acceptsImages: boolean;
  onAnnotate: () => void;
}) {
  const t = useT();
  const src = imageSrc(image.source);
  const annotateLabel = t(image.sketch ? "sk.edit_sketch" : "sk.annotate");
  const remove = () => useComposer.getState().removeImage(draftKey, image.id);
  return (
    <ImagePreview
      placement="attachment"
      src={src}
      alt={image.name}
      title={t("th.image_preview")}
      commentTarget={{ draftKey, origin: `draft:${image.id}`, name: image.name }}
      annotateLabel={annotateLabel}
      onAnnotate={onAnnotate}
    >
      {(preview) => (
        <ContextMenu>
          <ContextMenuTrigger asChild>
            <Attachment
              data={{
                id: image.id,
                type: "file",
                filename: image.name,
                mediaType: "Base64" in image.source ? image.source.Base64.media_type : "image/*",
                url: src,
              }}
              onRemove={remove}
              data-disabled={!acceptsImages || undefined}
              className={cn(image.comment && "flex w-auto max-w-56 bg-code")}
              title={!acceptsImages ? t("cb.model_no_images") : undefined}
            >
              <button
                type="button"
                onClick={preview}
                aria-label={t("th.image_preview")}
                className={cn(
                  "size-10 shrink-0 rounded-lg outline-none",
                  !acceptsImages && "opacity-40 grayscale",
                )}
              >
                <AttachmentPreview />
              </button>
              {/* 正文用 `#N` 指代这张图 */}
              <span className="pointer-events-none absolute bottom-0.5 left-0.5 rounded bg-background/85 px-1 text-2xs leading-4 font-medium text-foreground tabular-nums">
                #{image.number ?? index + 1}
              </span>
              {image.comment && <ImageCommentChip draftKey={draftKey} image={image} />}
              <AttachmentRemove label={t("cb.remove_image", { name: image.name })} />
            </Attachment>
          </ContextMenuTrigger>
          <ContextMenuContent className="w-44 rounded-xl border-0 bg-popover p-1 shadow-[var(--elevation-popover)]">
            <ContextMenuItem className="rounded-lg text-ui" onSelect={preview}>
              <EyeIcon className="size-4" />
              {t("th.image_preview")}
            </ContextMenuItem>
            <ContextMenuItem className="rounded-lg text-ui" onSelect={onAnnotate}>
              <PenToolIcon className="size-4" />
              {annotateLabel}
            </ContextMenuItem>
            <ContextMenuSeparator className="bg-border-subtle" />
            <ContextMenuItem variant="destructive" className="rounded-lg text-ui" onSelect={remove}>
              <Trash2Icon className="size-4" />
              {t("common.remove")}
            </ContextMenuItem>
          </ContextMenuContent>
        </ContextMenu>
      )}
    </ImagePreview>
  );
}

/** 光标所在的空白分隔 token；以 `//`、`scheme:/` 或含 `://` 时视为资源 URI 前缀；
 * `@` 开头（非 `@@`）视为工作区文件引用，`$` 开头（非 `$$`）搜索技能；bash 模式禁用这两种补全。 */
function resourceToken(
  text: string,
  cursor: number,
): { prefix: string; start: number; end: number } | null {
  let start = Math.min(cursor, text.length);
  while (start > 0 && !" \n\t".includes(text[start - 1])) start--;
  let end = Math.min(cursor, text.length);
  while (end < text.length && !/\s/.test(text[end])) end++;
  const prefix = text.slice(start, cursor);
  const isUri = prefix === "//" || prefix.endsWith(":/") || prefix.includes("://");
  if (isUri) return { prefix, start, end };
  const isAttachment = prefix.startsWith("@") && !prefix.startsWith("@@") && !text.startsWith("!");
  const isSkill = prefix.startsWith("$") && !prefix.startsWith("$$") && !text.startsWith("!");
  return isAttachment || isSkill ? { prefix, start, end } : null;
}

/** `model://` 仅用于触发只读模型选择器补全，不作为会话资源解析。 */
function isModelUriPrefix(prefix: string): boolean {
  return prefix.startsWith("model://");
}

/** `/compact [model]` 参数槽探测：尚未落定完整已配置模型时弹出只读模型选择器（含思考等级）。 */
function matchCompactModelOverlay(
  text: string,
  cursor: number,
  models: ModelInfo[],
): { prefix: string; query: string } | null {
  const match = /^([ \t]*\/compact[ \t]+)(\S*)$/.exec(text);
  if (!match || cursor < match[1].length) return null;
  const rawArg = match[2];
  if (rawArg && isCompleteModelSelector(rawArg, models)) return null;
  const query = rawArg.startsWith("model://") ? rawArg.slice("model://".length) : rawArg;
  return { prefix: match[1], query };
}

/** 按当前补全前缀挑选浮层标题，避免 @ 文件或 $ 技能统一显示为宽泛的 Resources。 */
function resourceHeadingKey(prefix: string): MsgKey {
  if (prefix.startsWith("@")) return "cb.files";
  if (prefix.startsWith("$") || prefix.startsWith("skill://")) return "cb.skills";
  if (prefix.startsWith("local://") || prefix === "local:/") return "cb.plans";
  if (prefix.startsWith("artifact://") || prefix === "artifact:/") return "cb.artifacts";
  if (prefix.startsWith("history://") || prefix === "history:/") return "cb.history";
  if (prefix.startsWith("tool://") || prefix === "tool:/") return "cb.tools";
  return "cb.resources";
}

/** 为内部资源 URI 补全项生成紧凑行尾标记（不对 `scheme://` 做路径斜杠拆分）。 */
function resourceHint(candidate: ResourceCandidate): string | undefined {
  const uri = candidate.uri;
  if (uri.startsWith("history://")) {
    const tail = uri.slice("history://".length);
    return tail.startsWith("transcript/") ? tail.slice("transcript/".length) : tail;
  }
  if (uri.startsWith("artifact://")) {
    const rest = uri.slice("artifact://".length);
    const slash = rest.indexOf("/");
    if (slash > 0 && slash < rest.length - 1) {
      const ns = rest.slice(0, slash);
      if (ns === "widgets") return "widget";
      if (ns === "sketches") return "sketch";
      if (ns === "images") return "image";
      if (ns === "artifacts") return "artifact";
      if (ns === "outputs") return "output";
      if (ns === "jobs") return "job";
      if (ns === "browser") return "browser";
    }
  }
  return undefined;
}

/**
 * 资源候选 → 补全条目。工作区 `@` 路径拆成文件名与所在目录：文件名完整显示并高亮命中字符，
 * 目录从左侧省略；内部资源 URI 保持完整可读标题与语义图标，完整 URI 放进侧边详情卡。
 */
function resourceSuggestion(candidate: ResourceCandidate): Suggestion {
  const label = candidate.label || candidate.uri;
  const matches = candidate.matches ?? [];
  const isWorkspacePath = candidate.uri.startsWith("@");
  const base = {
    key: candidate.uri,
    detail: candidate.description || undefined,
    icon: <RefKindIcon kind={candidate.kind} path={isWorkspacePath ? label : candidate.uri} />,
  };
  if (!isWorkspacePath || (candidate.kind !== "file" && candidate.kind !== "dir")) {
    return {
      ...base,
      title: label,
      titleMatches: matches,
      hint: resourceHint(candidate),
      signature: candidate.uri !== label ? candidate.uri : undefined,
    };
  }
  const slash = label.lastIndexOf("/");
  // 命中下标按 Unicode 标量计，换算时用码点数而不是 UTF-16 下标
  const offset = Array.from(label.slice(0, slash + 1)).length;
  return {
    ...base,
    title: `${label.slice(slash + 1)}${candidate.kind === "dir" ? "/" : ""}`,
    titleMatches: matches.filter((index) => index >= offset).map((index) => index - offset),
    subtitle: slash > 0 ? label.slice(0, slash) : undefined,
    subtitleMatches: matches.filter((index) => index < offset - 1),
    signature: label,
  };
}

/** 插件清单 → 斜杠命令；加载失败的插件不贡献命令。 */
function pluginSlashCommands(plugins: PluginInfo[] | null | undefined): SlashCommand[] {
  return (plugins ?? []).flatMap((plugin) =>
    plugin.error
      ? []
      : (plugin.commands ?? []).map((command) => ({
          name: command.name,
          description: command.description,
          usage: command.usage || undefined,
          params: command.params?.length ? command.params : undefined,
          plugin: plugin.name,
          needsSession: true,
          execution: command.execution ?? "main_operation",
          availableDuringTask: command.available_during_task ?? false,
          conflicts: command.conflicts?.length ? command.conflicts : ["swarm_member"],
          requires: command.requires?.length ? command.requires : undefined,
        })),
  );
}

const ModelControls = memo(function ModelControls({ sessionId }: { sessionId: string }) {
  const context = useTranscript((state) => state.bySession[sessionId]?.context);
  return (
    // 以操作按钮占位后的剩余宽度决定模型信息的详略。
    <div className="@container/model flex min-w-0 flex-1 items-center justify-end gap-1">
      {context && context.context_window > 0 && (
        <ContextRing sessionId={sessionId} context={context} />
      )}
      <ModelPicker sessionId={sessionId} />
    </div>
  );
});

type ComposerBarProps = {
  sessionId: string;
  /** 欢迎页：卡片内嵌在居中列里，不套底部 dock。 */
  inline?: boolean;
};

export function ComposerBar({ sessionId, inline = false }: ComposerBarProps) {
  const t = useT();
  const touch = useTouchInput();
  const editorRef = useRef<ComposerEditorHandle>(null);
  const composerCardRef = useRef<HTMLDivElement>(null);
  const editorBoxRef = useRef<HTMLDivElement>(null);
  const suggestionsId = useId();
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [cursor, setCursorState] = useState(
    () => useComposer.getState().drafts[sessionId]?.text.length ?? 0,
  );
  /** 同步镜像：连续插入多个引用时不必等重渲染拿最新光标。 */
  const cursorRef = useRef(cursor);
  const setCursor = (value: number) => {
    cursorRef.current = value;
    setCursorState(value);
  };
  /** 逐字键入中的光标位置：覆盖它的引用还在输入，不成形为控件；移动光标或非键入改动即清除。 */
  const [typingAt, setTypingAt] = useState<number | null>(null);
  const [reading, setReading] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [activeIndex, setActiveIndex] = useState(0);
  /** 命令浮层键盘焦点所在面板：list=一级命令列表，sub=右侧二级菜单。 */
  const [focusPane, setFocusPane] = useState<"list" | "sub">("list");
  const [subActiveIndex, setSubActiveIndex] = useState(-1);
  /** 混合命令从二级菜单点选自由文本入口时记录输入串，阶段二跳过子命令列表直入文本引导。 */
  const [preferHintFor, setPreferHintFor] = useState<string | null>(null);
  /** 必填参数为空时按下回车触发的温和强调态，下次编辑即清除。 */
  const [missingParamError, setMissingParamError] = useState(false);
  /** Esc 关闭补全或叶子填充后记下当时的输入，内容变化前不再弹出。 */
  const [dismissedAt, setDismissedAt] = useState<string | null>(null);
  /** 内联参数提示按命令路径维度持久隐藏（Esc / × 触发，逐字键入同命令参数不复活）。 */
  const [dismissedHintKey, setDismissedHintKey] = useState<string | null>(null);
  /** 点开命令胶囊编辑非自然语言参数的浮层开关。 */
  const [chipEditorOpen, setChipEditorOpen] = useState(false);
  const chipAnchorRef = useRef<HTMLElement | null>(null);
  const [resources, setResources] = useState<{
    prefix: string;
    items: ResourceCandidate[];
    scope: string;
  }>({ prefix: "", scope: "", items: [] });
  const plugins = useTranscript((state) => state.bySession[sessionId]?.plugins);

  const info = useTranscript((state) => state.bySession[sessionId]?.info);
  const draftSession = useSessions((state) => state.draftSession);
  const permissionOptions = usePermissionOptions(
    sessionId,
    sessionId === "draft-session" ? draftSession?.cwd : info?.cwd,
  )?.options;
  const draftPermission = effectivePermission(draftSession, permissionOptions);
  const promptRunning = useTranscript((state) => Boolean(state.bySession[sessionId]?.running));
  const compacting = useTranscript((state) => isCompacting(state.bySession[sessionId]));
  const activeOperationId = useTranscript(
    (state) =>
      state.bySession[sessionId]?.mainOperationId ??
      state.bySession[sessionId]?.activeOperationId ??
      null,
  );
  const connStatus = useConnection((state) => state.status);
  const everOnline = useConnection((state) => state.everOnline);
  const syncing = useSubscriptions((state) => Boolean(state.syncing[sessionId]));
  const blockedBySync = syncing || (everOnline && connStatus !== "online");
  const skillsWorking = useUi((state) => state.skillsWorking !== null);
  const creatingWorktree = useWorktrees(
    (state) => sessionId === "draft-session" && state.creatingDraft,
  );
  const worktreeStatus = sessionId === "draft-session" ? undefined : info?.worktree?.status;
  const blockedByWorktree =
    creatingWorktree ||
    worktreeStatus === "preparing" ||
    worktreeStatus === "prepare_failed" ||
    worktreeStatus === "cleaned";
  const running = promptRunning || Boolean(activeOperationId) || compacting || skillsWorking;
  const queueState = useQueue((state) => state[sessionId]);
  const readOnly = useTranscript((state) => Boolean(state.bySession[sessionId]?.readOnly));
  const recoverable = useTranscript((state) => state.bySession[sessionId]?.recoverable ?? null);
  const swarmRecovery = useTranscript((state) => recoverableSwarm(state.bySession[sessionId]));
  const suspendedBoost = useTranscript((state) => {
    const boost = state.bySession[sessionId]?.boost;
    return boost?.suspended ? boost : null;
  });
  const boostDismissed = useTranscript((state) => state.bySession[sessionId]?.boostDismissed);
  const pausedBoost = boostDismissed ? null : suspendedBoost;
  const canResume = !readOnly && Boolean(recoverable || swarmRecovery || pausedBoost);
  const phases = useTranscript((state) => state.bySession[sessionId]?.todos);
  const holder = useTranscript((state) => state.bySession[sessionId]?.holder);
  const focusCount = useUi((state) => state.focusComposer);
  const asks = useTranscript((state) => state.asks[sessionId]) ?? EMPTY_ASKS;
  const activeAsk = !inline && !readOnly ? (asks[0] ?? null) : null;
  const askState = useAsk((state) =>
    activeAsk ? (state.byRequest[activeAsk.request_id] ?? EMPTY_ASK_STATE) : EMPTY_ASK_STATE,
  );
  const askIndex = activeAsk
    ? Math.min(Math.max(askState.index, 0), Math.max(activeAsk.questions.length - 1, 0))
    : 0;
  const askQuestion = activeAsk ? (activeAsk.questions[askIndex] ?? null) : null;
  /** Ask 展开时下方白卡复用为当前题补充输入框，草稿按题隔离、屏蔽命令与 bash。 */
  const askExpanded = activeAsk !== null && !askState.parked && askQuestion !== null;
  const draftKey =
    askExpanded && activeAsk && askQuestion
      ? askDraftKey(activeAsk.request_id, askQuestion.id)
      : sessionId;
  const dictation = useDictation(readOnly ? null : draftKey, editorRef);
  const allDrafts = useComposer((state) => state.drafts);
  const draft = allDrafts[draftKey];
  const pending = useComposer((state) => state.pending[sessionId] ?? EMPTY_PENDING);
  const runningEnter = usePrefs((state) => state.runningEnter);
  const queueOnEnter = usePrefs((state) => state.queueOnEnter);
  // 首次收到 web.toml 之前不能假定用户已开启历史。
  const historyScope = usePrefs((state) => (state.loaded ? state.historyScope : "off"));
  const models = useConnection(selectModels);
  const builtinMetas = useConnection(selectCommands);
  const features = useConnection(selectFeatures);

  const text = draft?.text ?? "";
  const images = draft?.images ?? EMPTY_IMAGES;
  const committedImages = useTranscript((state) => state.bySession[draftKey]?.userImageCount);
  const historyImages = useTranscript((state) => state.bySession[draftKey]?.userImages);
  const base = images.length ? imageBase(images) : (committedImages ?? 0);
  const imageCount = base + images.length;
  useLayoutEffect(() => {
    if (committedImages === undefined || committedImages === base) return;
    const composer = useComposer.getState();
    const draft = composer.drafts[draftKey];
    if (draft) composer.restore(draftKey, rebaseDraftImages(draft, committedImages));
  }, [draftKey, base, committedImages]);
  const files = draft?.files ?? EMPTY_FILES;
  const pastes = draft?.pastes ?? EMPTY_PASTES;
  const hasAttachments = images.length > 0 || files.length > 0;
  const textPastes = useMemo(() => pasteSpans(text, pastes), [text, pastes]);
  const visiblePastes = useMemo(
    () => [...new Map(textPastes.map(({ paste }) => [paste.id, paste])).values()],
    [textPastes],
  );
  const isDraft = sessionId === "draft-session";
  const bashMode = !askExpanded && !draft?.prompt && text.startsWith("!");
  const model = parseSelector(leadSelector(info?.model ?? ""), models).model;
  // 目录尚未加载时交给 core 校验；已知模型未声明图片能力时按纯文本处理。
  const acceptsImages = !model || Boolean(model.inputs?.includes("image"));

  const askAnsweredCount = useMemo(() => {
    if (!activeAsk) return 0;
    return activeAsk.questions.filter((question) =>
      isQuestionAnswered(
        askState.selected[question.id],
        allDrafts[askDraftKey(activeAsk.request_id, question.id)],
      ),
    ).length;
  }, [activeAsk, askState.selected, allDrafts]);
  const askUnansweredIndex = useMemo(
    () => (activeAsk ? firstUnansweredIndex(activeAsk, askState.selected, allDrafts) : -1),
    [activeAsk, askState.selected, allDrafts],
  );
  const askAllAnswered = activeAsk !== null && askUnansweredIndex === -1;
  const askUploading = useMemo(
    () => (activeAsk ? hasUploadingAskFiles(activeAsk, allDrafts) : false),
    [activeAsk, allDrafts],
  );
  const askCurrentAnswered =
    activeAsk !== null &&
    askQuestion !== null &&
    isQuestionAnswered(askState.selected[askQuestion.id], draft);

  const todos = useMemo(() => (phases ?? []).flatMap((phase) => phase.items), [phases]);
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd);
  const draftCwd = draftSession?.cwd;
  const defaultCwd = useConnection((state) => state.config?.cwd);
  const effectiveCwd = (isDraft ? draftCwd : cwd) ?? defaultCwd;
  const mcpSnapshot = useMcp((state) => (effectiveCwd ? state.byCwd[effectiveCwd] : undefined));
  // 真实会话的目录尚未到达时，不能把启动目录的历史当成当前工作区。
  const historyCwd = isDraft ? draftCwd || defaultCwd : cwd;

  // biome-ignore lint/correctness/useExhaustiveDependencies: 工作区和范围也限定本轮翻阅的生命周期
  useLayoutEffect(() => {
    return () => {
      cancelInputHistory(draftKey);
    };
  }, [draftKey, historyCwd, historyScope]);

  const remember = (value: string) => recordInputHistory(historyScope, historyCwd, value);

  // 外部（非编辑器 onChange）直接改写草稿（如测试 setText、切回历史草稿）时，
  // 保持 cursor 不越界；若之前在旧文本末尾且新文本更长，则随之推进到新末尾。
  const prevTextLenRef = useRef(text.length);
  // biome-ignore lint/correctness/useExhaustiveDependencies: setCursor 是稳定内联 setter
  useEffect(() => {
    const prevLen = prevTextLenRef.current;
    prevTextLenRef.current = text.length;
    if (cursorRef.current > text.length) {
      setCursor(text.length);
    } else if (cursorRef.current === prevLen && text.length > prevLen && typingAt === null) {
      setCursor(text.length);
    }
  }, [text, typingAt]);

  // ---------- 补全 ----------

  const token = useMemo(() => resourceToken(text, cursor), [text, cursor]);
  const tokenPrefix = token?.prefix ?? "";
  const resourceScope = isDraft ? `cwd:${effectiveCwd ?? ""}` : `session:${sessionId}`;
  // 插件清单由 refreshSideData 在会话打开时统一拉取；这里只做投影。
  const pluginCommands = useMemo(() => pluginSlashCommands(plugins), [plugins]);
  const commands = useMemo(() => {
    const builtinCommands = builtinMetas.map(fromMeta);
    const builtin = new Set(builtinCommands.map((command) => command.name));
    return [...builtinCommands, ...pluginCommands.filter((command) => !builtin.has(command.name))];
  }, [builtinMetas, pluginCommands]);
  const swarmSummary = useTranscript((state) => state.bySession[sessionId]?.swarm);
  const swarmPresent = Boolean(swarmSummary);
  const swarmActive = Boolean(swarmSummary && swarmSummary.phase !== "off");
  const swarmStale = Boolean(
    swarmSummary &&
      (swarmSummary.phase === "pending" ||
        swarmSummary.phase === "planning" ||
        (swarmSummary.phase !== "off" && swarmSummary.paused)),
  );
  const swarmMember = Boolean(info?.agent_preset?.startsWith("swarm-"));
  const planActive = Boolean(
    isDraft ? (draftSession?.plan ?? info?.plan_active) : info?.plan_active,
  );
  const enteringPlan = useTranscript((state) => state.bySession[sessionId]?.enteringPlan);
  const planSubmitted = useTranscript((state) => state.bySession[sessionId]?.planSubmitted);
  const grill = (isDraft ? (draftSession?.grill ?? info?.grill) : info?.grill) ?? "off";
  const grillActive = planActive && grill !== "off";
  const goalView = useTranscript((state) => state.bySession[sessionId]?.goal);
  const goalExists = Boolean(goalView);
  const goalActive = goalView?.phase === "active";
  const goalUnfinished = Boolean(goalView && goalView.phase !== "complete");
  const goalResumable = goalView?.phase === "paused" || goalView?.phase === "blocked";
  const activeAgents = useTranscript((state) => {
    const agents = state.bySession[sessionId]?.agents;
    if (!agents) return false;
    return Object.values(agents).some(
      (agent) => agent.status === "running" || agent.status === "queued",
    );
  });
  const sessionPlans = useTranscript((state) =>
    isDraft ? undefined : state.bySession[sessionId]?.plans,
  );
  const planPresent = useMemo(() => Boolean(pickConfirmPlan(sessionPlans)), [sessionPlans]);
  const fusionPending = useTranscript((state) =>
    isDraft ? false : Boolean(state.bySession[sessionId]?.fusionPending),
  );
  const commandCtx = useMemo<CommandContext>(
    () => ({
      isDraft,
      promptRunning,
      skillsWorking,
      readOnly,
      swarmActive,
      swarmPresent,
      swarmMember,
      swarmStale,
      planActive,
      planPresent,
      grill,
      grillActive,
      goalExists,
      goalActive,
      goalUnfinished,
      goalResumable,
      fusionPending,
      engineLocked: Boolean(info?.engine_locked),
      activeWork: promptRunning || activeAgents,
      autonomy: isDraft ? (draftSession?.autonomy ?? info?.autonomy) : info?.autonomy,
      permission: isDraft ? draftPermission : info?.permission,
      permissionModes:
        permissionOptions?.modes
          .filter((option) => option.available)
          .map((option) => option.mode) ?? [],
      mcpServers: mcpSnapshot?.servers,
    }),
    [
      isDraft,
      promptRunning,
      skillsWorking,
      readOnly,
      swarmActive,
      swarmPresent,
      swarmMember,
      swarmStale,
      planActive,
      planPresent,
      grill,
      grillActive,
      goalExists,
      goalActive,
      goalUnfinished,
      goalResumable,
      fusionPending,
      info?.engine_locked,
      activeAgents,
      draftSession?.autonomy,
      info?.autonomy,
      info?.permission,
      draftPermission,
      permissionOptions,
      mcpSnapshot?.servers,
    ],
  );
  const slashTrigger = useMemo(() => {
    if (askExpanded || draft?.prompt) return null;
    // 外部直接改 store（测试、粘贴恢复）时 cursor 可能还没收到选区回调，
    // 若整串仍是纯头部 `/token` 则按 text.length 对齐，否则严格以实际光标位置为准。
    const effectiveCursor =
      /^\/[\p{L}\p{N}_-]*$/u.test(text) && cursor === 0 ? text.length : cursor;
    return findSlashTrigger(text, effectiveCursor, commands);
  }, [askExpanded, draft?.prompt, text, cursor, commands]);
  const commandMenuCtx = useMemo<CommandContext>(
    () => (slashTrigger?.hasBody ? { ...commandCtx, hasDraftBody: true } : commandCtx),
    [commandCtx, slashTrigger?.hasBody],
  );
  const commandEntries = useMemo(() => {
    if (askExpanded || dismissedAt === text || !slashTrigger) return [];
    return buildCommandEntries(text, commands, features, commandMenuCtx, slashTrigger.end);
  }, [askExpanded, dismissedAt, text, commands, features, commandMenuCtx, slashTrigger]);

  // ---------- 引用控件 ----------

  const parsedCommand = useMemo(
    () =>
      askExpanded || bashMode || draft?.prompt
        ? null
        : parseCommandChip(text, commands, commandCtx, typingAt, features, hasAttachments),
    [
      askExpanded,
      bashMode,
      draft?.prompt,
      text,
      commands,
      commandCtx,
      typingAt,
      features,
      hasAttachments,
    ],
  );
  const command = parsedCommand ? { start: parsedCommand.start, end: parsedCommand.end } : null;
  const fileNames = useMemo(() => files.map((file) => file.name), [files]);
  const spans = useMemo(
    () =>
      bashMode
        ? []
        : scanRefs(text, { command, imageCount, fileNames }).filter(
            (span) => typingAt === null || typingAt < span.from || typingAt > span.to,
          ),
    [bashMode, text, command, imageCount, fileNames, typingAt],
  );
  const resourceTokens = useMemo(
    () => [...new Set(spans.filter((span) => span.kind === "resource").map((span) => span.token))],
    [spans],
  );
  const refInfo = useRefInfo(
    isDraft ? null : sessionId,
    resourceTokens,
    isDraft ? effectiveCwd : undefined,
  );
  const resourceTitles = useFiles((state) =>
    isDraft ? undefined : state.bySession[sessionId]?.resourceTitles,
  );
  const chips: EditorChip[] = spans
    .filter((span) => !textPastes.some((paste) => span.from < paste.to && paste.from < span.to))
    .flatMap((span): EditorChip[] => {
      const at = { from: span.from, to: span.to };
      if (span.kind === "command" && parsedCommand) {
        const chipArgs = parsedCommand.chipArgs.map((arg) => arg.value);
        const lastDesc =
          parsedCommand.chipArgs.at(-1)?.matchedChoice?.description ||
          parsedCommand.command.description;
        const baseDetail = parsedCommand.invalidReason ?? lastDesc;
        const detail = parsedCommand.editable
          ? baseDetail
            ? `${baseDetail} · ${t("cmd.click_to_edit")}`
            : t("cmd.click_to_edit")
          : (parsedCommand.invalidReason ?? parsedCommand.command.description);
        return [
          {
            ...at,
            chip: {
              kind: "command",
              label: parsedCommand.typedName,
              args: chipArgs.length > 0 ? chipArgs : undefined,
              detail,
              interactive: parsedCommand.editable,
              active: chipEditorOpen,
              tone: parsedCommand.invalidReason ? "invalid" : undefined,
            },
          },
        ];
      }
      if (span.kind === "image") {
        const n = Number(span.token.slice(1));
        const image = images[n - base - 1];
        const source = image?.source ?? historyImages?.[n]?.source;
        return source || n <= base
          ? [
              {
                ...at,
                chip: {
                  kind: "image",
                  label: span.token,
                  detail: image?.name,
                  thumb: source && imageSrc(source),
                },
              },
            ]
          : [];
      }
      if (span.kind === "file-ref") {
        const file = files.find((entry) => entry.name === span.token.slice(1));
        if (!file) return [];
        const where = file.path ?? (file.uploading ? t("cb.uploading") : t("cb.file_pending"));
        return [
          {
            ...at,
            chip: {
              kind: "file-ref",
              label: file.name,
              iconPath: file.path ?? file.name,
              detail: `${where} · ${formatBytes(file.size)}`,
            },
          },
        ];
      }
      const info = refInfo(span.token);
      if (!info) return [];
      const planTitle =
        info.kind === "local"
          ? sessionPlans?.find((plan) => plan.path === span.token)?.title
          : undefined;
      const artKind = span.token.startsWith("@") ? null : artifactKindOf(span.token);
      const label = planTitle
        ? resolveArtifactTitle({ uri: span.token, kind: "plan", planTitle })
        : artKind && info.label === basenameOfUri(span.token)
          ? resolveArtifactTitle({
              uri: span.token,
              kind: artKind,
              backendTitle: resourceTitles?.[span.token],
            })
          : info.label;
      return [
        {
          ...at,
          chip: {
            ...info,
            label,
            detail: formatResourceChipDetail(span.token, info),
            iconPath: span.token.startsWith("@") ? (info.detail ?? info.label) : span.token,
          },
        },
      ];
    });
  for (const { from, to, paste } of textPastes) {
    chips.push({
      from,
      to,
      chip: {
        kind: "paste",
        label: `#${imageCount + visiblePastes.indexOf(paste) + 1}`,
        detail: `${t("cb.pasted_text")} · ${t("cb.paste_stats", paste)}`,
      },
    });
  }
  chips.sort((left, right) => left.from - right.from);
  // 指纹不含缩略图 data URL（可能几 MB），图片身份由 id 表达。
  const chipsKey = `${chips
    .map(
      ({ from, to, chip }) =>
        `${from}:${to}:${chip.kind}:${chip.label}:${chip.args?.join("\0") ?? ""}:${chip.detail ?? ""}:${chip.interactive ? 1 : 0}:${chip.active ? 1 : 0}:${chip.tone ?? ""}`,
    )
    .join("\n")}|${images.map((image) => image.id).join(",")}`;
  // biome-ignore lint/correctness/useExhaustiveDependencies: chipsKey 是 chips 的内容指纹，避免每次渲染都重建装饰
  const stableChips = useMemo(() => chips, [chipsKey]);
  const planChip =
    parsedCommand?.command.name === "plan" &&
    !parsedCommand.command.plugin &&
    stableChips.some(({ chip }) => chip.kind === "command");
  const showGrill = planChip || enteringPlan !== undefined || (planActive && !planSubmitted);

  const canEditCommandChip = Boolean(parsedCommand?.editable && !bashMode);
  useEffect(() => {
    if (!canEditCommandChip) setChipEditorOpen(false);
  }, [canEditCommandChip]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: 切换会话或 Ask 题目草稿时复位编辑器瞬态状态
  useEffect(() => {
    setChipEditorOpen(false);
    setDismissedAt(null);
    setDismissedHintKey(null);
    setMissingParamError(false);
    setTypingAt(null);
    setCursor(useComposer.getState().drafts[draftKey]?.text.length ?? 0);
  }, [sessionId, draftKey]);

  useEffect(() => {
    if (!tokenPrefix || isModelUriPrefix(tokenPrefix)) return;
    if (isDraft) {
      const workspaceQuery =
        tokenPrefix.startsWith("@") ||
        tokenPrefix.startsWith("$") ||
        tokenPrefix.startsWith("skill://") ||
        tokenPrefix === "//" ||
        tokenPrefix === "model:/";
      if (!effectiveCwd || !workspaceQuery) return;
    }
    let alive = true;
    const timer = window.setTimeout(() => {
      rpc
        .call<{ candidates: ResourceCandidate[] }>("resource/complete", {
          ...(isDraft ? { cwd: effectiveCwd } : { session_id: sessionId }),
          prefix: tokenPrefix,
        })
        .then(
          (result) =>
            alive &&
            setResources({
              prefix: tokenPrefix,
              scope: resourceScope,
              items: result.candidates,
            }),
        )
        .catch(
          () =>
            alive &&
            setResources({
              prefix: tokenPrefix,
              scope: resourceScope,
              items: [],
            }),
        );
    }, 120);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [isDraft, sessionId, effectiveCwd, resourceScope, tokenPrefix]);

  const resourceItems =
    token && resources.scope === resourceScope && resources.prefix === tokenPrefix
      ? resources.items
      : EMPTY_RESOURCES;
  const activeResourceSuggestions = useMemo(
    () =>
      dismissedAt === text || resourceItems.length === 0
        ? EMPTY_SUGGESTIONS
        : resourceItems.map(resourceSuggestion),
    [dismissedAt, text, resourceItems],
  );
  // 资源补全（`@路径` / `skill://`）在命令参数内优先弹出，不与阶段二参数浮层冲突；
  // 若命令胶囊已收拢完整非自然语言参数且无缺失必填项（如 `/export ./notes.md`），不叠放多余引导条。
  const stage2 = useMemo(() => {
    if (
      askExpanded ||
      draft?.prompt ||
      chipEditorOpen ||
      commandEntries.length > 0 ||
      activeResourceSuggestions.length > 0 ||
      token !== null
    ) {
      return null;
    }
    const resolved = resolveStage2(
      text,
      cursor,
      commands,
      features,
      commandCtx,
      preferHintFor === text,
    );
    if (
      resolved?.kind === "hint" &&
      !resolved.missingRequired &&
      typingAt === null &&
      parsedCommand &&
      parsedCommand.chipArgs.length > 0 &&
      parsedCommand.end === text.length
    ) {
      return null;
    }
    return resolved;
  }, [
    askExpanded,
    draft?.prompt,
    chipEditorOpen,
    text,
    commandEntries.length,
    activeResourceSuggestions.length,
    token,
    cursor,
    commands,
    features,
    commandCtx,
    preferHintFor,
    typingAt,
    parsedCommand,
  ]);

  const compactModelTarget = useMemo(() => {
    if (
      askExpanded ||
      draft?.prompt ||
      chipEditorOpen ||
      commandEntries.length > 0 ||
      dismissedAt === text ||
      isDraft ||
      models.length === 0
    ) {
      return null;
    }
    return matchCompactModelOverlay(text, cursor, models);
  }, [
    askExpanded,
    draft?.prompt,
    chipEditorOpen,
    commandEntries.length,
    dismissedAt,
    text,
    isDraft,
    cursor,
    models,
  ]);

  const modelUriOpen =
    !askExpanded &&
    !chipEditorOpen &&
    commandEntries.length === 0 &&
    dismissedAt !== text &&
    compactModelTarget === null &&
    isModelUriPrefix(tokenPrefix);
  const activeOverlay = chipEditorOpen
    ? null
    : commandEntries.length > 0
      ? "commands"
      : compactModelTarget !== null || modelUriOpen
        ? "models"
        : activeResourceSuggestions.length > 0
          ? "resources"
          : dismissedAt !== text && stage2?.kind === "choices"
            ? "args"
            : null;
  const liveOverlayPayload = useMemo(() => {
    if (activeOverlay === "commands") return { kind: "commands" as const, entries: commandEntries };
    if (activeOverlay === "models") {
      if (compactModelTarget !== null) {
        return {
          kind: "models" as const,
          mode: "compact" as const,
          prefix: compactModelTarget.prefix,
          query: compactModelTarget.query,
        };
      }
      return {
        kind: "models" as const,
        mode: "uri" as const,
        query: tokenPrefix.slice("model://".length),
      };
    }
    if (activeOverlay === "args" && stage2?.kind === "choices")
      return { kind: "args" as const, state: stage2 };
    if (activeOverlay === "resources")
      return {
        kind: "resources" as const,
        heading: resourceHeadingKey(tokenPrefix),
        items: activeResourceSuggestions,
      };
    return null;
  }, [
    activeOverlay,
    commandEntries,
    compactModelTarget,
    stage2,
    tokenPrefix,
    activeResourceSuggestions,
  ]);
  const overlayPayload = useFrozenValue(liveOverlayPayload);

  // 内联参数提示条（不悬浮、不遮挡工具栏）：仅参数为空、缺必填报错或空动态列表时显示，
  // 一旦开始输入自由文本自动收起；Esc / × 按命令路径持久隐藏，同命令继续键入不复活。
  const hintKey = stage2?.kind === "hint" ? `${stage2.command.name}:${stage2.commandPath}` : null;
  useEffect(() => {
    if (dismissedHintKey !== null && dismissedHintKey !== hintKey) {
      setDismissedHintKey(null);
    }
  }, [dismissedHintKey, hintKey]);
  const showInlineHint = Boolean(
    stage2?.kind === "hint" &&
      !chipEditorOpen &&
      !stage2.disabledReason &&
      dismissedHintKey !== hintKey &&
      (stage2.empty || missingParamError || Boolean(stage2.emptyDynamicNotice)),
  );
  const displayInlineHint = useFrozenValue(
    showInlineHint && stage2?.kind === "hint" ? stage2 : null,
  );
  const dismissInlineHint = () => {
    if (hintKey) setDismissedHintKey(hintKey);
    setMissingParamError(false);
  };

  const displayParsedCommand = useFrozenValue(parsedCommand?.editable ? parsedCommand : null);
  const displayPending = useFrozenValue(pending.length > 0 ? pending : null);
  const activeCommandEntry =
    activeOverlay === "commands"
      ? commandEntries[Math.min(Math.max(activeIndex, 0), commandEntries.length - 1)]
      : undefined;
  const activeSubmenu = useMemo(
    () =>
      activeCommandEntry
        ? buildSubmenuItems(activeCommandEntry.command, commandMenuCtx)
        : { sections: [], flat: [] },
    [activeCommandEntry, commandMenuCtx],
  );
  const ghostHint =
    !bashMode && !chipEditorOpen && activeResourceSuggestions.length === 0 && token === null
      ? stage2?.ghostPlaceholder
      : undefined;

  // 当前工作区尚未拉过 MCP 快照时，高亮 `/mcp`、进入 `/mcp ` 或点开 `/mcp` 胶囊编辑时按需刷新一次。
  const needsMcpServers =
    !mcpSnapshot &&
    Boolean(effectiveCwd) &&
    (activeCommandEntry?.command.name === "mcp" ||
      stage2?.command.name === "mcp" ||
      (chipEditorOpen && parsedCommand?.command.name === "mcp"));
  useEffect(() => {
    if (!needsMcpServers || !effectiveCwd) return;
    void useMcp
      .getState()
      .refresh(isDraft ? { cwd: effectiveCwd } : { sessionId, cwd: effectiveCwd })
      .catch(() => undefined);
  }, [needsMcpServers, effectiveCwd, isDraft, sessionId]);

  const commandListKey =
    activeOverlay === "commands"
      ? commandEntries
          .map((entry) => `${entry.command.name}:${entry.disabledReason ?? ""}`)
          .join("|")
      : activeOverlay === "args" && stage2?.kind === "choices"
        ? `${stage2.autoHighlightFirst ? "1" : "0"}|${stage2.items.map((item) => `${item.key}:${item.disabledReason ?? ""}`).join("|")}`
        : activeOverlay === "resources"
          ? String(activeResourceSuggestions.length)
          : "";

  // biome-ignore lint/correctness/useExhaustiveDependencies: 候选集合变化时复位高亮与二级面板焦点
  useEffect(() => {
    setFocusPane("list");
    setSubActiveIndex(-1);
    setActiveIndex(
      activeOverlay === "commands"
        ? firstEnabledIndex(commandEntries)
        : activeOverlay === "args" && stage2?.kind === "choices"
          ? stage2.autoHighlightFirst
            ? firstEnabledOptionIndex(stage2.items)
            : -1
          : 0,
    );
  }, [activeOverlay, commandListKey]);

  // ---------- 输入框 ----------

  useEffect(() => {
    if (focusCount > 0) editorRef.current?.focus();
  }, [focusCount]);

  const setText = (value: string, caret?: number, targetKey = draftKey) => {
    if (value !== text) {
      setDismissedAt(null);
      setMissingParamError(false);
      if (preferHintFor !== value) setPreferHintFor(null);
    }
    useComposer.getState().setText(targetKey, value);
    if (caret !== undefined && targetKey === draftKey) {
      setCursor(caret);
      setTypingAt(null);
      requestAnimationFrame(() => editorRef.current?.setCaret(caret));
    }
  };

  /** 填入命令或参数文本到输入框（不自动执行），光标落至指定位置并按需关闭或续展补全。 */
  const fillCommandText = (
    value: string,
    closeMenu: boolean,
    preferHint = false,
    caret = value.length,
  ) => {
    useComposer.getState().setText(draftKey, value);
    setDismissedAt(closeMenu ? value : null);
    setDismissedHintKey(null);
    setPreferHintFor(preferHint ? value : null);
    setFocusPane("list");
    setSubActiveIndex(-1);
    setMissingParamError(false);
    setCursor(caret);
    setTypingAt(null);
    requestAnimationFrame(() => editorRef.current?.setCaret(caret));
  };

  /** 就地执行不影响正文的命令（如 `/model`、`/context`、`/autonomy dont_ask`），先剥离刚键入的 `/xxx` 再运行。 */
  const runPreservingDraft = (commandText: string, trigger: NonNullable<typeof slashTrigger>) => {
    const stripped = stripTriggerFromDraft(text, trigger);
    useComposer.getState().setText(draftKey, stripped.body);
    setDismissedAt(null);
    setFocusPane("list");
    setSubActiveIndex(-1);
    setMissingParamError(false);
    setCursor(stripped.caret);
    setTypingAt(null);
    requestAnimationFrame(() => editorRef.current?.setCaret(stripped.caret));
    runSlash(sessionId, commandText, commands, features, undefined, {
      preserveDraft: true,
      onSubmit: remember,
    });
  };

  const pickCommand = (index: number, submitExact = false) => {
    const entry = commandEntries[index];
    if (!entry) return;
    if (entry.disabledReason) {
      toast(entry.disabledReason);
      return;
    }
    const command = entry.command;
    const trigger = slashTrigger;

    // 精确输入完整命令名（如 `/usage`）且无必填参数、默认分支可用时，Enter 直接执行；
    // Tab / 模糊输入（如 `/us`）/ 点击仍展开 `/usage ` 并打开参数菜单。
    if (submitExact && trigger && !trigger.hasBody) {
      const loweredQuery = trigger.query.toLowerCase();
      const isExactName =
        loweredQuery === command.name.toLowerCase() ||
        Boolean(command.aliases?.some((alias) => alias.toLowerCase() === loweredQuery));
      const hasRequiredRoot = Boolean(
        command.params?.[0]?.required || (command.plugin && command.usage?.startsWith("<")),
      );
      if (isExactName && !hasRequiredRoot) {
        const invocation = resolveCommandInvocation(text, commands, commandCtx, features, {
          hasAttachments,
        });
        if (invocation && !invocation.missingRequiredParam && !invocation.errorToast) {
          send();
          return;
        }
      }
    }

    // 输入框已有正文时的命令分流：
    // 1. 只读/弹窗/无参配置类（如 `/model`、`/context`、`/tools`）：剥离 `/xxx` 并直接执行，原草稿不动；
    // 2. 可包裹正文的命令（如 `/swarm`、`/plan`、`/goal`、`/grill`、`/ask`）：剥离当前位置的 `/xxx`
    //    并把命令前置到草稿开头，完整保留已有正文与附件；
    // 3. 含子菜单的就地配置命令（如 `/autonomy`、`/permission`、`/mcp`）：切到二级子菜单供直接选择。
    if (trigger?.hasBody) {
      if (isDraftPreservingInstantCommand(command)) {
        runPreservingDraft(`/${command.name}`, trigger);
        return;
      }
      if (commandAcceptsBody(command)) {
        const prefix = `/${command.name} `;
        const root = command.params?.[0];
        const hasBodySubChoices = Boolean(
          root &&
            (root.kind === "choice" || root.kind === "dynamic") &&
            buildSubmenuItems(command, commandMenuCtx).flat.some(
              (item) => item.key.startsWith("choice:") && item.acceptsBody && !item.disabledReason,
            ),
        );
        const applied = applySlashCommandPrefix(text, trigger, prefix, {
          keepCaretInBody: !hasBodySubChoices,
        });
        fillCommandText(applied.text, !hasBodySubChoices, false, applied.caret);
        return;
      }
      const sub = buildSubmenuItems(command, commandMenuCtx);
      const firstSub = firstEnabledOptionIndex(sub.flat);
      if (firstSub >= 0) {
        setActiveIndex(index);
        setFocusPane("sub");
        setSubActiveIndex(firstSub);
        return;
      }
      runPreservingDraft(`/${command.name}`, trigger);
      return;
    }

    if (command.params?.length || command.usage) {
      fillCommandText(`/${command.name} `, false);
      return;
    }
    if (
      runSlash(sessionId, `/${command.name}`, commands, features, undefined, { onSubmit: remember })
    ) {
      setCursor(0);
    }
  };

  const pickSubAction = (action: SubmenuAction) => {
    const disabled = activeCommandEntry?.disabledReason ?? action.disabledReason;
    if (disabled) {
      toast(disabled);
      return;
    }
    const trigger = slashTrigger;
    if (trigger?.hasBody && activeCommandEntry) {
      if (isDraftPreservingSubAction(activeCommandEntry.command, action)) {
        runPreservingDraft(action.fillText.trim(), trigger);
        return;
      }
      const applied = applySlashCommandPrefix(text, trigger, action.fillText, {
        keepCaretInBody: true,
      });
      fillCommandText(applied.text, true, Boolean(action.preferHint), applied.caret);
      return;
    }
    fillCommandText(action.fillText, action.closeMenu, Boolean(action.preferHint));
  };

  const pickArgChoice = (index: number) => {
    if (stage2?.kind !== "choices") return;
    const item = stage2.items[index];
    if (!item) return;
    if (item.disabledReason) {
      toast(item.disabledReason);
      return;
    }
    const trailing = text.slice(stage2.replaceEnd);
    if (trailing.trim().length > 0) {
      const header = item.fillText.trimEnd();
      const body = trailing.replace(/^[ \t]+/, "");
      const sep = body.startsWith("\n") ? "" : " ";
      const nextText = `${header}${sep}${body}`;
      fillCommandText(nextText, true, false, header.length + sep.length);
      return;
    }
    fillCommandText(item.fillText, item.closeMenu);
  };

  const pickResource = (index: number) => {
    const candidate = resourceItems[index];
    if (!candidate || !token) return;
    const suffix = candidate.append_space ? " " : "";
    const next = `${text.slice(0, token.start)}${candidate.uri}${suffix}${text.slice(token.end)}`;
    setText(next, token.start + candidate.uri.length + suffix.length);
  };

  const pickModelUri = (selector: string) => {
    if (!token) return;
    const inserted = `model://${selector} `;
    const next = `${text.slice(0, token.start)}${inserted}${text.slice(token.end)}`;
    setDismissedAt(null);
    setText(next, token.start + inserted.length);
    window.requestAnimationFrame(() => editorRef.current?.focus());
  };

  const pickCompactModel = (prefix: string, selector: string) => {
    const next =
      selector === COMPACT_CURRENT_MODEL || !selector ? "/compact" : `${prefix}${selector}`;
    setDismissedAt(next);
    setText(next, next.length);
    window.requestAnimationFrame(() => editorRef.current?.focus());
  };

  const compactCurrentSpecials = useMemo(() => {
    const currentLabel = formatModelLabel(info?.model, models);
    return [
      {
        value: COMPACT_CURRENT_MODEL,
        label: currentLabel
          ? `${t("pop.ctx_compact_current_model")} (${currentLabel})`
          : t("pop.ctx_compact_current_model"),
        keywords: ["current", "default", "当前", "默认"],
      },
    ];
  }, [info?.model, models, t]);

  /** 「+」菜单：在光标处插入补全前缀，前后补空白使其成为独立 token；`/` 也支持在已有草稿里直接插入触发。 */
  const insertTrigger = (prefix: string) => {
    const at = Math.min(cursor, text.length);
    const before = at > 0 && !/\s/.test(text[at - 1]) ? " " : "";
    const after = at < text.length && !/\s/.test(text[at]) ? " " : "";
    setText(
      `${text.slice(0, at)}${before}${prefix}${after}${text.slice(at)}`,
      at + before.length + prefix.length,
    );
  };

  // ---------- 图片与文件 ----------

  /** 在光标处插入一个引用 token（`#N` / `#name`），基于 store 里最新的文本，可连续调用。 */
  const insertRef = (token: string, targetKey = draftKey) => {
    const current = useComposer.getState().drafts[targetKey]?.text ?? "";
    const caret =
      targetKey === draftKey ? Math.min(cursorRef.current, current.length) : current.length;
    const next = insertToken(current, caret, token);
    setText(next.text, next.caret, targetKey);
  };

  /** 按路径引用的文件进草稿：引用名去重后在光标处插入 `#name`。 */
  const addFileRef = (
    file: Omit<ComposerFile, "id" | "name">,
    fileName: string,
    targetKey = draftKey,
  ): string => {
    const taken = (useComposer.getState().drafts[targetKey]?.files ?? []).map(
      (entry) => entry.name,
    );
    const name = uniqueRefName(fileName, taken);
    const id = nanoid();
    useComposer.getState().addFile(targetKey, { ...file, id, name });
    insertRef(`#${name}`, targetKey);
    return id;
  };

  /** 图片始终作为图片草稿并插入 `#N`；其余文件上传到会话目录、按路径引用。
   * 草稿会话还没有会话目录，文件留在浏览器里，发送时建出会话后再上传。 */
  const addFiles = async (selected: File[], targetKey = draftKey) => {
    const pictures = selected.filter(isSupportedImageFile);
    for (const file of selected) {
      if (pictures.includes(file)) continue;
      if (file.size > UPLOAD_MAX_BYTES) {
        toast.error(t("cb.too_large", { name: file.name }));
        continue;
      }
      if (isDraft) {
        addFileRef({ size: file.size, blob: file }, file.name, targetKey);
        continue;
      }
      const id = addFileRef({ size: file.size, blob: file, uploading: true }, file.name, targetKey);
      uploadSessionFile(sessionId, file)
        .then((stored) =>
          useComposer.getState().updateFile(targetKey, id, {
            path: stored.path,
            size: stored.size,
            uploading: false,
            blob: undefined,
          }),
        )
        .catch((error) => {
          useComposer.getState().removeFile(targetKey, id);
          toast.error(t("cb.upload_failed", { name: file.name, error: errorText(error) }));
        });
    }
    if (pictures.length === 0) return;
    setReading(true);
    try {
      const results = await Promise.allSettled(pictures.map(readImage));
      for (const result of results) {
        if (result.status !== "fulfilled") continue;
        const number = useComposer
          .getState()
          .addImage(
            targetKey,
            result.value,
            useTranscript.getState().bySession[targetKey]?.userImageCount,
          );
        insertRef(`#${number}`, targetKey);
      }
      const failed = results.filter((result) => result.status === "rejected").length;
      if (failed > 0) toast.error(t("cb.read_failed", { n: failed }));
    } finally {
      setReading(false);
    }
  };

  /** 服务端文件选取器：直接引用 core 所在机器上的文件，不复制。 */
  const browseServer = () => {
    const targetKey = draftKey;
    useUi.getState().set({
      folderPicker: {
        open: true,
        start: (isDraft ? draftCwd : cwd) || undefined,
        onPickFiles: (entries) => {
          for (const entry of entries)
            addFileRef({ size: entry.size ?? 0, path: entry.path }, entry.name, targetKey);
        },
      },
    });
  };

  /** 原地替换图片（保持 `#N` 不变）或在光标处追加图片。仅「Save & Attach」递增画板版本。 */
  const applySketchResult = async (
    result: SketchResult,
    replaceTarget?: { id: string; sketchUri?: string },
    targetKey = draftKey,
  ) => {
    const source: ImageSource = {
      Base64: { media_type: result.mediaType, data: result.base64 },
    };
    const canPersist =
      !isDraft &&
      targetKey === sessionId &&
      shouldAutoPersistSketch(result.document, replaceTarget?.sketchUri);
    let savedUri: string | null = null;
    if (canPersist) {
      try {
        savedUri = await persistSketchSnapshot(sessionId, result.document, {
          sourceUri: replaceTarget?.sketchUri,
          title: result.document.title,
        });
      } catch (error) {
        toast.error(t("sk.save_version_failed", { error: errorText(error) }));
      }
    }

    const composer = useComposer.getState();
    const exists =
      replaceTarget !== undefined &&
      (composer.drafts[targetKey]?.images.some((img) => img.id === replaceTarget.id) ?? false);
    if (result.mode === "replace" && replaceTarget && exists) {
      composer.updateImage(targetKey, replaceTarget.id, {
        name: result.file.name,
        source,
        sketch: result.document,
        sketchUri: savedUri ?? replaceTarget.sketchUri,
      });
      // 仅在正文已引用旧画板 URI 时原地递增，避免强行插入用户原本没有或已删除的 artifact 引用。
      if (savedUri && replaceTarget.sketchUri) {
        const curText = useComposer.getState().drafts[targetKey]?.text ?? "";
        if (curText.includes(replaceTarget.sketchUri)) {
          composer.setText(targetKey, curText.replace(replaceTarget.sketchUri, savedUri));
        }
      }
    } else {
      const number = composer.addImage(
        targetKey,
        {
          id: nanoid(),
          name: result.file.name,
          source,
          sketch: result.document,
          sketchUri: savedUri ?? undefined,
        },
        useTranscript.getState().bySession[targetKey]?.userImageCount,
      );
      insertRef(`#${number}`, targetKey);
      if (savedUri) insertRef(savedUri, targetKey);
    }
    requestAnimationFrame(() => editorRef.current?.focus());
  };

  /** 打开空画板绘制新草图。 */
  const openDrawSketch = () => {
    const targetKey = draftKey;
    const realSession = !isDraft && targetKey === sessionId ? sessionId : undefined;
    openSketch({
      sessionId: realSession,
      defaultCanvasMode: "infinite",
      draftScope: "chat",
      allowReplace: false,
      onConfirm: (result) => applySketchResult(result, undefined, targetKey),
      onSaveVersion: realSession
        ? async (result) => {
            const uri = await persistSketchSnapshot(realSession, result.document, {
              title: result.document.title,
            });
            if (uri) {
              toast.success(t("sk.save_version_ok", { uri }), { position: "bottom-center" });
            }
          }
        : undefined,
    });
  };

  /** 对草稿中的图片附件打开画板（草图无损二次编辑，普通图片打底标注，支持 Replace/Append 切换）。 */
  const editDraftImage = (image: ComposerAttachment) => {
    const targetKey = draftKey;
    const realSession = !isDraft && targetKey === sessionId ? sessionId : undefined;
    openSketch({
      sessionId: realSession,
      sourceUri: image.sketchUri,
      initialDocument: image.sketch,
      backgroundImage: image.sketch
        ? undefined
        : { src: imageDataUrl(image.source), name: image.name },
      defaultCanvasMode: "infinite",
      draftScope: "chat",
      defaultName: image.name,
      allowReplace: !image.comment,
      onConfirm: (result) => applySketchResult(result, image, targetKey),
      onSaveVersion: realSession
        ? async (result) => {
            const uri = await persistSketchSnapshot(realSession, result.document, {
              sourceUri: image.sketchUri,
              title: result.document.title ?? image.name,
            });
            if (uri) {
              toast.success(t("sk.save_version_ok", { uri }), { position: "bottom-center" });
            }
          }
        : undefined,
    });
  };

  const onPaste = (event: ClipboardEvent, view: EditorView): boolean => {
    const data = event.clipboardData;
    if (!data) return false;
    const raw = data.getData(REFS_MIME);
    if (raw) {
      const payload = JSON.parse(raw) as RefsPayload;
      const composer = useComposer.getState();
      const current = composer.drafts[draftKey] ?? { text: "", images: [], files: [] };
      const absorbed = absorbRefs(current, payload, base);
      composer.restore(draftKey, {
        ...current,
        images: absorbed.images,
        files: absorbed.files,
        pastes: absorbed.pastes,
      });
      view.dispatch(view.state.replaceSelection(absorbed.text), {
        userEvent: "input.paste",
        scrollIntoView: true,
      });
      event.preventDefault();
      return true;
    }
    const pasted = [...data.files];
    if (pasted.length > 0) void addFiles(pasted);
    const plain = data.getData("text/plain");
    const fileNamesOnly =
      pasted.length > 0 &&
      plain.replace(/\r\n/g, "\n").trim() === pasted.map((file) => file.name).join("\n");
    if (!fileNamesOnly && isLargePaste(plain)) {
      const paste = createPaste(nanoid(), plain);
      useComposer.getState().addPaste(draftKey, paste);
      view.dispatch(view.state.replaceSelection(pasteToken(paste.id)), {
        userEvent: "input.paste",
        scrollIntoView: true,
      });
      event.preventDefault();
      return true;
    }
    if (pasted.length === 0 || (plain.trim() && !fileNamesOnly)) return false;
    event.preventDefault();
    return true;
  };

  /** 复制带 `#N` / `#name` 引用的片段时附上被引用的附件，粘贴回任一输入框仍指向原内容。 */
  const onCopy = (event: ClipboardEvent, view: EditorView, cut: boolean): boolean => {
    const { from, to } = view.state.selection.main;
    const slice = view.state.sliceDoc(from, to);
    const refs = scanRefs(slice, { imageCount, fileNames }).filter(
      (span) => span.kind === "image" || span.kind === "file-ref",
    );
    const selectedPastes = [
      ...new Map(pasteSpans(slice, pastes).map(({ paste }) => [paste.id, paste])).values(),
    ];
    if ((refs.length === 0 && selectedPastes.length === 0) || !event.clipboardData) return false;
    const picked: ComposerAttachment[] = [];
    const order = new Map<number, number>();
    for (const span of refs) {
      const n = Number(span.token.slice(1));
      if (span.kind !== "image" || n <= base || order.has(n)) continue;
      const number = base + picked.length + 1;
      picked.push({ ...images[n - base - 1], number });
      order.set(n, number);
    }
    const names = new Set(
      refs.filter((span) => span.kind === "file-ref").map((span) => span.token.slice(1)),
    );
    const payload: RefsPayload = {
      text: remapImageRefs(slice, imageCount, (n) => order.get(n) ?? n),
      images: picked,
      pastes: selectedPastes,
      // 还没上传的浏览器文件无法跨输入框传递，只带有路径的文件。
      files: files
        .filter((file) => names.has(file.name) && file.path)
        .map(({ id, name, size, path }) => ({ id, name, size, path })),
    };
    event.clipboardData.setData("text/plain", expandPastes(slice, pastes));
    event.clipboardData.setData(REFS_MIME, JSON.stringify(payload));
    event.preventDefault();
    if (cut) view.dispatch(view.state.replaceSelection(""), { userEvent: "delete.cut" });
    return true;
  };

  const onDrop = (event: DragEvent<HTMLDivElement>) => {
    setDragging(false);
    const dropped = [...event.dataTransfer.files];
    if (dropped.length === 0) return;
    event.preventDefault();
    if (askExpanded && askState.submitting) return;
    void addFiles(dropped);
  };

  // ---------- 发送 ----------

  const local = usePersonal(sessionId);
  const attached =
    images.length > 0 || files.length > 0 || (!askExpanded && local.items.length > 0);
  // 运行中投递的插队/排队项必须是完整输入：还在上传或尚未上传的文件先挡住。
  const canSend =
    (text.trim().length > 0 || attached) &&
    !readOnly &&
    !reading &&
    !blockedBySync &&
    !blockedByWorktree &&
    !skillsWorking &&
    !queueState?.saving &&
    !files.some((file) => file.uploading || (running && !file.path));

  /** 运行中的投递方式：`queue` 排队，`active` 按「运行中回车」补充或中断；`alternate` 即 Ctrl+Enter。 */
  const send = (
    alternate = false,
    mode: "queue" | "active" = alternate !== queueOnEnter ? "queue" : "active",
  ) => {
    if (!canSend) return;
    dictation.cancel();
    if (!askExpanded && local.items.length) {
      void sendPersonal(sessionId, draft, base, acceptsImages);
      return;
    }
    if ((running || draft?.prompt) && !acceptsImages && images.length) {
      toast.warning(t("cb.images_retained"));
      return;
    }
    const outgoing = splitDraftImages({ text, images, files, pastes }, acceptsImages);
    if (outgoing.keep.images.length > 0) toast.warning(t("cb.images_retained"));
    const trimmed = expandPastes(
      draft?.prompt ? outgoing.send.text : outgoing.send.text.trim(),
      pastes,
    );
    const sendingImages = outgoing.send.images;
    if (!trimmed && sendingImages.length === 0 && files.length === 0) return;
    const rememberSubmitted = () => {
      if (historyScope === "off") return;
      // 先去掉本条附件的引用，再展开粘贴，避免误删粘贴里的同名文本。
      let reusable = trimmed;
      if (attached) {
        let body = outgoing.send.text;
        if (sendingImages.length) body = remapImageRefs(body, sendingImages.length, () => null);
        if (files.length) body = remapFileRefs(body, fileNames, () => null);
        reusable = expandPastes(body.trim(), pastes);
      }
      // 普通消息去掉前导空白或附件后，不应在召回时变成可执行的 ! 命令。
      remember(reusable.startsWith("!") ? ` ${reusable}` : reusable);
    };

    if (bashMode && !attached) {
      const exclude = trimmed.startsWith("!!");
      const command = trimmed.slice(exclude ? 2 : 1).trim();
      if (!command) return;
      if (running) {
        toast(t("cb.bash_busy"));
        return;
      }
      remember(trimmed);
      useComposer.getState().clearDraft(sessionId);
      void runBash(sessionId, command, exclude);
      return;
    }
    // `.` 独占整条输入时是 /retry 的快捷写法：转写成命令，走同一套门控。
    const dispatch = trimmed === "." ? "/retry" : trimmed;
    const invocation =
      !draft?.prompt &&
      resolveCommandInvocation(dispatch, commands, commandCtx, features, {
        hasAttachments: attached,
      });
    if (invocation) {
      // 必填命令参数留空直接回车（且无其他门控/语法错误）：保留草稿，点亮内联参数提示条上的必填提示。
      if (
        !attached &&
        !(invocation.command.name === "boost" && suspendedBoost) &&
        invocation.missingRequiredParam &&
        !invocation.gateFailure &&
        !invocation.invalidArgsMessage
      ) {
        const pendingHint = resolveStage2(text, text.length, commands, features, commandCtx);
        if (pendingHint?.kind === "hint" && pendingHint.missingRequired) {
          setDismissedHintKey(null);
          setMissingParamError(true);
          return;
        }
      }
      if (
        runSlash(
          sessionId,
          dispatch,
          commands,
          features,
          attached
            ? {
                images: sendingImages,
                files,
                keepDraft: outgoing.keep,
                sentDraft: draft ?? { text, images, files, pastes },
              }
            : undefined,
          { onSubmit: rememberSubmitted },
        )
      ) {
        return;
      }
    }

    rememberSubmitted();
    const input = draft?.prompt
      ? promptParts(draft, trimmed)
      : toInput(trimmed, sendingImages, files);
    if (!running) {
      useComposer.getState().restore(sessionId, outgoing.keep);
      const uploads = files.filter((file) => !file.path);
      const sentDraft = draft ?? { text, images, files, pastes };
      stashSubmittedDraft(sessionId, sentDraft);
      void sendPrompt(sessionId, input, {
        mode: draft?.prompt?.mode,
        ...(uploads.length > 0 ? { uploads: { files: uploads, draft: sentDraft } } : {}),
      });
      return;
    }

    if (!activeOperationId) {
      toast(t("q.unsynced"));
      return;
    }
    const queueOnly = compacting || mode === "queue";
    if (queueOnly || runningEnter === "interrupt" || draft?.prompt) {
      void enqueue(
        sessionId,
        activeOperationId,
        { input, mode: draft?.prompt?.mode },
        draft,
        !queueOnly && runningEnter === "interrupt",
      );
      return;
    }
    if (!supported(sessionId)) return;
    useComposer.getState().restore(sessionId, outgoing.keep);
    const item: PendingItem = {
      key: nanoid(),
      kind: "steer",
      targetOperationId: activeOperationId,
      text: trimmed,
      images: sendingImages,
      files,
    };
    useComposer.getState().pushPending(sessionId, item);
    requestThreadFollow(sessionId);
    void rpc
      .call<SteerResult>("session/steer", {
        session_id: sessionId,
        input,
        target_operation_id: activeOperationId,
      })
      .then((result) => {
        const composer = useComposer.getState();
        if (!result.accepted) {
          void enqueue(sessionId, activeOperationId, { input }).then((saved) => {
            if (saved) {
              composer.removePending(sessionId, item.key);
              if (saved === true) toast(t("cb.steer_queued"));
            } else
              composer.updatePending(sessionId, item.key, {
                kind: "queue",
                local: "draft",
                recovered: draftFromPrompt({ input }),
              });
          });
        } else {
          useSessions.getState().bumpSession(sessionId)?.("completed");
          if (result.id != null) {
            steeringAccepted(sessionId, item, result.id);
          }
        }
      })
      .catch((error) => {
        const composer = useComposer.getState();
        composer.updatePending(sessionId, item.key, {
          kind: "queue",
          local: "unknown",
          recovered: draftFromPrompt({ input }),
        });
        toast.error(t("cb.steer_failed", { error: errorText(error) }));
      });
  };

  const stop = () => {
    if (blockedBySync) return;
    void rpc
      .call(
        skillsWorking ? "skills/cancel" : "session/cancel",
        skillsWorking
          ? {}
          : {
              session_id: sessionId,
              ...(activeOperationId ? { operation_id: activeOperationId } : {}),
            },
      )
      .catch((error) => toast.error(t("cb.stop_failed", { error: errorText(error) })));
  };

  const editPending = (item: PendingItem) => {
    void manage(sessionId, item, "edit").then(() => editorRef.current?.focus());
  };
  const sendPendingNow = (item: PendingItem) => {
    void manage(sessionId, item, "send_now");
  };

  const removePending = async (item: PendingItem) => {
    if (item.kind === "queue") {
      await manage(sessionId, item, "remove");
      return;
    }
    if (item.steerId === undefined) return;
    try {
      const result = await rpc.call<{ removed: boolean }>("session/unsteer", {
        session_id: sessionId,
        id: item.steerId,
        target_operation_id: item.targetOperationId,
      });
      if (result.removed) useComposer.getState().removePending(sessionId, item.key);
      else toast(t("cb.unsteer_late"));
    } catch (error) {
      toast.error(t("cb.unsteer_failed", { error: errorText(error) }));
    }
  };

  // ---------- Ask 作答动作 ----------

  const submitAsk = async () => {
    if (!activeAsk || reading) return;
    const currentState = useAsk.getState().byRequest[activeAsk.request_id] ?? EMPTY_ASK_STATE;
    const drafts = { ...useComposer.getState().drafts };
    if (hasUploadingAskFiles(activeAsk, drafts)) return;
    const retained: ComposerAttachment[] = [];
    for (const question of activeAsk.questions) {
      const key = askDraftKey(activeAsk.request_id, question.id);
      const current = drafts[key];
      if (!current) continue;
      const outgoing = splitDraftImages(current, acceptsImages);
      drafts[key] = outgoing.send;
      retained.push(...outgoing.keep.images);
    }
    if (retained.length > 0) toast.warning(t("cb.images_retained"));
    const missing = firstUnansweredIndex(activeAsk, currentState.selected, drafts);
    if (missing !== -1) {
      useAsk.getState().setIndex(activeAsk.request_id, missing);
      return;
    }
    dictation.cancel();
    const result = buildAskResult(activeAsk, currentState.selected, drafts);
    if (await resolveAsk(sessionId, activeAsk.request_id, result)) {
      retainDraftImages(sessionId, retained);
    }
  };

  const skipAsk = () => {
    if (!activeAsk) return;
    void resolveAsk(sessionId, activeAsk.request_id, { answers: [] });
  };

  /** 选选项：单选在输入框为空且非末题时自动跳下一题；输入框已有补充内容时不抢跳。 */
  const pickAskOption = (question: AskQuestion, label: string) => {
    if (!activeAsk) return;
    const prevSelected =
      useAsk.getState().byRequest[activeAsk.request_id]?.selected[question.id] ?? [];
    const wasSelected = prevSelected.includes(label);
    useAsk.getState().toggleOption(activeAsk.request_id, question, label);
    const currentDraft =
      useComposer.getState().drafts[askDraftKey(activeAsk.request_id, question.id)];
    if (
      !question.multi &&
      !wasSelected &&
      !hasAskDraftContent(currentDraft) &&
      askIndex + 1 < activeAsk.questions.length
    ) {
      useAsk.getState().setIndex(activeAsk.request_id, askIndex + 1);
    }
  };

  /** Ask 编辑器内回车或点击主按钮：未全答先去下一题/首道未答题，全答完直接提交。 */
  const advanceOrSubmitAsk = () => {
    if (!activeAsk) return;
    const currentState = useAsk.getState().byRequest[activeAsk.request_id] ?? EMPTY_ASK_STATE;
    const currentDrafts = useComposer.getState().drafts;
    const missing = firstUnansweredIndex(activeAsk, currentState.selected, currentDrafts);
    if (missing === -1) {
      void submitAsk();
      return;
    }
    const nextIndex = askIndex + 1 < activeAsk.questions.length ? askIndex + 1 : missing;
    useAsk.getState().setIndex(activeAsk.request_id, nextIndex);
  };

  // Ask 展开态的选项区快捷键：仅当焦点不在编辑器/输入控件且无弹窗打开时生效。
  const askShortcutRef = useRef({
    pickAskOption,
    advanceOrSubmitAsk,
    submitAsk,
  });
  askShortcutRef.current = { pickAskOption, advanceOrSubmitAsk, submitAsk };

  useEffect(() => {
    if (!askExpanded || !activeAsk || !askQuestion || askState.submitting) return;
    const requestId = activeAsk.request_id;
    const totalQuestions = activeAsk.questions.length;
    const onWindowKeyDown = (event: KeyboardEvent) => {
      if (
        event.defaultPrevented ||
        event.isComposing ||
        event.ctrlKey ||
        event.metaKey ||
        event.altKey
      ) {
        return;
      }
      if (
        document.querySelector(
          '[data-state="open"]:is([role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"])',
        )
      ) {
        return;
      }
      const el = document.activeElement;
      if (
        el instanceof HTMLElement &&
        (el.isContentEditable ||
          el.tagName === "INPUT" ||
          el.tagName === "TEXTAREA" ||
          el.tagName === "SELECT" ||
          el.closest(".cm-editor, .xterm"))
      ) {
        return;
      }
      const options = askQuestion.options;
      const store = useAsk.getState();
      const state = store.byRequest[requestId] ?? EMPTY_ASK_STATE;
      const currentHighlight =
        options.length > 0
          ? Math.min(
              Math.max(state.highlight[askQuestion.id] ?? defaultAskHighlight(askQuestion), 0),
              options.length - 1,
            )
          : 0;

      if (event.key === "Escape") {
        event.preventDefault();
        store.setParked(requestId, true);
        return;
      }
      if (options.length > 0 && (event.key === "ArrowUp" || event.key === "k")) {
        event.preventDefault();
        store.setHighlight(
          requestId,
          askQuestion.id,
          (currentHighlight - 1 + options.length) % options.length,
        );
        return;
      }
      if (options.length > 0 && (event.key === "ArrowDown" || event.key === "j")) {
        event.preventDefault();
        store.setHighlight(requestId, askQuestion.id, (currentHighlight + 1) % options.length);
        return;
      }
      if (
        totalQuestions > 1 &&
        (event.key === "ArrowLeft" || (event.key === "Tab" && event.shiftKey))
      ) {
        event.preventDefault();
        store.setIndex(requestId, (askIndex - 1 + totalQuestions) % totalQuestions);
        return;
      }
      if (
        totalQuestions > 1 &&
        (event.key === "ArrowRight" || (event.key === "Tab" && !event.shiftKey))
      ) {
        event.preventDefault();
        store.setIndex(requestId, (askIndex + 1) % totalQuestions);
        return;
      }
      if (options.length > 0 && /^[1-9]$/.test(event.key)) {
        const optionIndex = Number(event.key) - 1;
        const option = options[optionIndex];
        if (option) {
          event.preventDefault();
          store.setHighlight(requestId, askQuestion.id, optionIndex);
          askShortcutRef.current.pickAskOption(askQuestion, option.label);
        }
        return;
      }
      if (options.length > 0 && event.key === " ") {
        const option = options[currentHighlight];
        if (option) {
          event.preventDefault();
          askShortcutRef.current.pickAskOption(askQuestion, option.label);
        }
        return;
      }
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        const currentDrafts = useComposer.getState().drafts;
        const currentAnswered = isQuestionAnswered(
          state.selected[askQuestion.id],
          currentDrafts[askDraftKey(requestId, askQuestion.id)],
        );
        if (!currentAnswered && options[currentHighlight]) {
          askShortcutRef.current.pickAskOption(askQuestion, options[currentHighlight].label);
          return;
        }
        askShortcutRef.current.advanceOrSubmitAsk();
      }
    };
    window.addEventListener("keydown", onWindowKeyDown);
    return () => window.removeEventListener("keydown", onWindowKeyDown);
  }, [askExpanded, activeAsk, askQuestion, askIndex, askState.submitting]);

  // ---------- 键盘 ----------

  /** 编辑器按键：返回 true 表示已处理。输入法组字期间编辑器不会调用这里。 */
  const onKeyDown = (event: KeyboardEvent, view: EditorView | null): boolean => {
    const handled = () => {
      event.preventDefault();
      return true;
    };
    // 先处理换行，避免触屏回车选中补全、执行命令或提交 Ask 回答。
    if (event.key === "Enter" && (touch || event.shiftKey || event.altKey)) {
      if (!view) return false;
      view.dispatch(view.state.replaceSelection("\n"), {
        userEvent: "input",
        scrollIntoView: true,
      });
      return handled();
    }
    if (activeOverlay === "commands" && commandEntries.length > 0) {
      const subCount = activeSubmenu.flat.length;
      if (focusPane === "sub" && subCount > 0) {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          const step = event.key === "ArrowDown" ? 1 : -1;
          setSubActiveIndex((index) => stepEnabledOptionIndex(activeSubmenu.flat, index, step));
          return handled();
        }
        if (event.key === "ArrowLeft" || event.key === "Escape") {
          setFocusPane("list");
          setSubActiveIndex(-1);
          return handled();
        }
        if (event.key === "Tab" || event.key === "Enter") {
          const chosen = subActiveIndex >= 0 ? activeSubmenu.flat[subActiveIndex] : undefined;
          if (chosen) pickSubAction(chosen);
          return handled();
        }
      } else {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          const step = event.key === "ArrowDown" ? 1 : -1;
          setActiveIndex((index) => stepEnabledIndex(commandEntries, index, step));
          return handled();
        }
        if (
          event.key === "ArrowRight" &&
          activeCommandEntry &&
          !activeCommandEntry.disabledReason &&
          subCount > 0
        ) {
          const firstSub = firstEnabledOptionIndex(activeSubmenu.flat);
          if (firstSub >= 0) {
            setFocusPane("sub");
            setSubActiveIndex(firstSub);
            return handled();
          }
        }
        if (event.key === "Tab" || event.key === "Enter") {
          pickCommand(activeIndex, event.key === "Enter");
          return handled();
        }
        if (event.key === "Escape") {
          setDismissedAt(text);
          return handled();
        }
      }
    } else if (activeOverlay === "args" && stage2?.kind === "choices" && stage2.items.length > 0) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        const step = event.key === "ArrowDown" ? 1 : -1;
        const firstEnabled = firstEnabledOptionIndex(stage2.items);
        if (step === -1 && !stage2.autoHighlightFirst && activeIndex === firstEnabled) {
          setActiveIndex(-1);
          return handled();
        }
        const next = stepEnabledOptionIndex(stage2.items, activeIndex, step);
        if (next >= 0) setActiveIndex(next);
        return handled();
      }
      if (event.key === "Tab") {
        const target = activeIndex >= 0 ? activeIndex : firstEnabledOptionIndex(stage2.items);
        if (target >= 0 && !stage2.items[target]?.disabledReason) {
          pickArgChoice(target);
        }
        return handled();
      }
      if (event.key === "Enter") {
        if (activeIndex >= 0 && !stage2.items[activeIndex]?.disabledReason) {
          pickArgChoice(activeIndex);
          return handled();
        }
        // 未高亮子命令（默认分支/混合命令自由文本态）或全项不可用时，回车直接交由正常提交流程裁决。
      }
      if (event.key === "Escape") {
        setDismissedAt(text);
        return handled();
      }
    } else if (activeOverlay === "resources" && activeResourceSuggestions.length > 0) {
      const count = activeResourceSuggestions.length;
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        const step = event.key === "ArrowDown" ? 1 : -1;
        setActiveIndex((index) => (index + step + count) % count);
        return handled();
      }
      if (event.key === "Tab" || event.key === "Enter") {
        pickResource(activeIndex);
        return handled();
      }
      if (event.key === "Escape") {
        setDismissedAt(text);
        return handled();
      }
    } else if (showInlineHint && event.key === "Escape") {
      dismissInlineHint();
      return handled();
    }
    if (askExpanded) {
      if (event.key === "Escape") {
        useAsk.getState().setParked(activeAsk.request_id, true);
        return handled();
      }
      if (event.key === "Enter") {
        advanceOrSubmitAsk();
        return handled();
      }
      return false;
    }
    if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      if (historyScope === "off" || activeOverlay || chipEditorOpen || reading) return false;
      if (files.some((file) => file.uploading)) return false;
      return handleInputHistory(event, view, (direction, caret) => {
        const next = browseInputHistory(draftKey, historyScope, historyCwd, direction, caret);
        if (next) {
          setDismissedAt(next.text);
          setMissingParamError(false);
        }
        return next;
      });
    }
    if (event.key === "Enter") {
      send(event.ctrlKey || event.metaKey);
      return handled();
    }
    return false;
  };

  const onEditorChange = (value: string, caret: number, typed: boolean, deleted = false) => {
    setText(value);
    setCursor(caret);
    setTypingAt((prev) => (typed || (deleted && prev !== null) ? caret : null));
  };

  const onEditorCursor = (caret: number) => {
    setCursor(caret);
    setTypingAt(null);
  };

  const onEditorBlur = () => {
    setTypingAt(null);
  };

  const onChipClick = (entry: EditorChip, element: HTMLElement) => {
    if (entry.chip.kind !== "command" || !parsedCommand?.editable) return;
    chipAnchorRef.current = element;
    setTypingAt(null);
    setChipEditorOpen((open) => {
      if (open) {
        requestAnimationFrame(() => editorRef.current?.focus());
        return false;
      }
      return true;
    });
  };

  const applyChipEdit = (
    nextText: string,
    nextCaret: number,
    close: boolean,
    expectsText: boolean,
  ) => {
    useComposer.getState().setText(draftKey, nextText);
    setDismissedAt(close && !expectsText ? nextText : null);
    setPreferHintFor(null);
    setMissingParamError(false);
    setCursor(nextCaret);
    setTypingAt(null);
    if (close) {
      setChipEditorOpen(false);
      requestAnimationFrame(() => editorRef.current?.setCaret(nextCaret));
    }
  };

  const closeChipEditor = (restoreFocus: boolean) => {
    setChipEditorOpen(false);
    if (restoreFocus) requestAnimationFrame(() => editorRef.current?.focus());
  };

  const getChipAnchor = () =>
    editorRef.current?.commandChipElement() ?? chipAnchorRef.current ?? editorBoxRef.current;

  // ---------- 渲染 ----------

  if (readOnly) {
    return (
      <ComposerDock inline={inline}>
        <div className="flex min-h-14 items-center gap-3 rounded-2xl bg-muted px-4 py-3 text-sm text-muted-foreground ring-1 ring-inset ring-border-subtle">
          <LockIcon className="size-4 shrink-0" />
          <span className="min-w-0 flex-1">
            {t("cb.readonly", {
              held: holder
                ? t("cb.readonly_by", { frontend: holder.frontend, pid: holder.pid })
                : "",
            })}
          </span>
          {!info?.parent_session_id && (
            <Button
              size="xs"
              variant="secondary"
              className="h-7 rounded-lg px-2.5 text-xs"
              onClick={() =>
                void reacquire(sessionId).catch((error) =>
                  toast.error(t("cb.acquire_failed", { error: errorText(error) })),
                )
              }
            >
              {t("cb.acquire")}
            </Button>
          )}
        </div>
      </ComposerDock>
    );
  }

  const altKey = "Ctrl+Enter";
  const queueKey = queueOnEnter ? "Enter" : altKey;
  const activeKey = queueOnEnter ? altKey : "Enter";
  const activeLabel = t(`cb.${runningEnter}_send`);
  let placeholder = "";
  if (askExpanded) {
    const hasSelection = askQuestion && (askState.selected[askQuestion.id]?.length ?? 0) > 0;
    if (!askQuestion?.options.length) placeholder = t("req.placeholder_composer");
    else placeholder = t(hasSelection ? "req.other_composer" : "req.custom_composer");
  } else if (skillsWorking) {
    placeholder = t("cb.skills_busy");
  } else if (compacting) {
    placeholder = t("cb.ph_compacting");
  } else if (running && touch) {
    placeholder = t(`cb.ph_touch_${runningEnter}`);
  } else if (running) {
    placeholder = t(queueOnEnter ? `cb.ph_queue_${runningEnter}` : `cb.ph_${runningEnter}`, {
      key: altKey,
    });
  } else if (inline) {
    placeholder = t("cb.ph_draft");
  }
  const askIsLast = activeAsk ? askIndex >= activeAsk.questions.length - 1 : true;
  const askShowSubmit = askAllAnswered || askIsLast;
  const askCanSubmit = askAllAnswered && !askUploading && !reading && !askState.submitting;
  const dictationButton = dictation.supported && (
    <IconButton
      label={t(dictation.active ? "cb.stop_dictation" : "cb.dictate")}
      size="md"
      side="top"
      active={dictation.active}
      disabled={dictation.phase === "stopping"}
      className={cn(dictation.active && "bg-brand/10 text-brand hover:text-brand")}
      onPointerDown={(event) => event.preventDefault()}
      onClick={dictation.toggle}
    >
      {dictation.active ? <MicOffIcon /> : <MicIcon />}
    </IconButton>
  );

  return (
    <ComposerDock inline={inline}>
      <div className="relative">
        {/* 会话输入区保留状态托盘；欢迎页状态条独立放在输入卡下方。 */}
        {/* biome-ignore lint/a11y/noStaticElementInteractions: 拖放区仅接收文件，键盘用户通过附件按钮操作 */}
        <div
          onDragOver={(event) => {
            if (!event.dataTransfer.types.includes("Files")) return;
            event.preventDefault();
            setDragging(true);
          }}
          onDragLeave={(event) => {
            // 进出子元素也会触发 dragleave；只有真正离开拖放区才收起高亮，避免闪烁。
            if (!event.currentTarget.contains(event.relatedTarget as Node | null))
              setDragging(false);
          }}
          onDrop={onDrop}
          className={cn(
            "relative rounded-[22px] bg-[var(--composer-tray)] p-1.5",
            dragging && "ring-2 ring-brand/40",
          )}
        >
          {!inline && !askExpanded && <ComposerStatus sessionId={sessionId} todos={todos} />}
          {showGrill && (
            <GrillBar
              key={sessionId}
              sessionId={sessionId}
              grill={enteringPlan ?? (planActive ? grill : (draft?.planGrill ?? "off"))}
              onDraftChange={
                !planActive && draft
                  ? (planGrill) =>
                      useComposer.getState().restore(sessionId, { ...draft, planGrill })
                  : undefined
              }
              disabled={readOnly || blockedBySync || enteringPlan !== undefined}
            />
          )}
          <FoldPanel open={!inline && !askExpanded && !running && canResume}>
            {canResume && (
              <div className="px-1 pb-1.5">
                <div className="flex items-center gap-2.5 rounded-xl bg-code px-3 py-2 text-xs ring-1 ring-inset ring-border-subtle">
                  <PauseIcon className="size-3.5 shrink-0 text-warn" />
                  <span className="min-w-0 flex-1 truncate text-muted-foreground">
                    <span className="font-medium text-foreground">
                      {pausedBoost ? boostLabel(pausedBoost) : t("cb.recoverable_title")}
                    </span>
                    {pausedBoost
                      ? null
                      : (() => {
                          const parts: string[] = [];
                          const suspendedAgents = recoverable?.suspended_agents ?? 0;
                          if (recoverable?.prompt_suspended) parts.push(t("cb.recoverable_turn"));
                          if (suspendedAgents > 0) {
                            parts.push(t("cb.recoverable_agents", { n: suspendedAgents }));
                          }
                          if (recoverable?.active_goal) parts.push(t("cb.recoverable_goal"));
                          const interrupted = swarmRecovery?.pulse?.interrupted ?? 0;
                          if (interrupted > 0) {
                            parts.push(t("sb.status_swarm_interrupted", { n: interrupted }));
                          } else if (swarmRecovery?.paused || recoverable?.swarm_paused) {
                            parts.push(t("cb.recoverable_swarm"));
                          }
                          return parts.length > 0 ? ` · ${parts.join(" · ")}` : "";
                        })()}
                  </span>
                  <Button
                    size="xs"
                    variant="success"
                    disabled={blockedBySync}
                    onClick={() => void retrySession(sessionId)}
                  >
                    <PlayIcon className="size-3 fill-current" />
                    {t("cb.resume_work")}
                  </Button>
                  {pausedBoost && (
                    <BoostAbandon
                      key={pausedBoost.task_id}
                      sessionId={sessionId}
                      taskId={pausedBoost.task_id}
                      disabled={blockedBySync}
                    />
                  )}
                  <Button
                    size="icon-xs"
                    variant="ghost"
                    aria-label={t("cb.dismiss_recoverable")}
                    onClick={() =>
                      useTranscript.getState().mutate(sessionId, (view) => {
                        view.recoverable = null;
                        view.swarmRecoveryDismissed = true;
                        view.boostDismissed = true;
                      })
                    }
                    className="text-text-tertiary hover:text-foreground"
                  >
                    <XIcon className="size-3.5" />
                  </Button>
                </div>
              </div>
            )}
          </FoldPanel>
          {!inline &&
            !askExpanded &&
            (draft?.prompt?.mode ||
              queueState?.saving ||
              queueState?.unknown ||
              queueState?.queue?.paused ||
              queueState?.queue?.submitting) && (
              <div className="px-4 py-1 text-ui text-muted-foreground" role="status">
                {draft?.prompt?.mode === "ask" && "Ask · "}
                {queueState?.saving
                  ? t("q.saving")
                  : queueState?.unknown
                    ? t("q.unknown")
                    : queueState?.queue?.paused
                      ? t(`q.${queueState.queue.paused}`)
                      : queueState?.queue?.submitting
                        ? t("q.submitting")
                        : t("q.readonly")}
              </div>
            )}
          <FoldPanel open={!inline && !askExpanded && pending.length > 0}>
            {displayPending && (
              <div className="pb-1.5">
                <PendingList
                  items={displayPending}
                  onRemove={(item) => void removePending(item)}
                  onEdit={editPending}
                  onSendNow={compacting ? undefined : sendPendingNow}
                  onMove={(key, toIndex) => move(sessionId, key, toIndex)}
                />
              </div>
            )}
          </FoldPanel>
          {activeAsk && (
            <Suspense fallback={null}>
              <LazyAskTray
                request={activeAsk}
                expanded={askExpanded}
                submitting={askState.submitting}
                currentIndex={askIndex}
                answeredCount={askAnsweredCount}
                selectedByQuestion={askState.selected}
                highlightByQuestion={askState.highlight}
                drafts={allDrafts}
                queueCount={asks.length}
                onSelectIndex={(index) => useAsk.getState().setIndex(activeAsk.request_id, index)}
                onHighlight={(questionId, optionIndex) =>
                  useAsk.getState().setHighlight(activeAsk.request_id, questionId, optionIndex)
                }
                onPickOption={pickAskOption}
                onToggleExpanded={() =>
                  useAsk.getState().setParked(activeAsk.request_id, askExpanded)
                }
                onSkip={skipAsk}
              />
            </Suspense>
          )}

          <Popover
            open={activeOverlay !== null}
            onOpenChange={(open) => {
              if (!open) setDismissedAt(text);
            }}
          >
            <PopoverAnchor asChild>
              {/* biome-ignore lint/a11y/noStaticElementInteractions: 点击空白处聚焦输入框只是鼠标便利 */}
              {/* biome-ignore lint/a11y/useKeyWithClickEvents: 键盘本就在输入框内 */}
              <div
                ref={composerCardRef}
                inert={askExpanded && askState.submitting}
                onClick={(event) => {
                  if (event.target === event.currentTarget) editorRef.current?.focus();
                }}
                className={cn(
                  "@container/composer relative rounded-[16px] bg-card transition-shadow",
                  bashMode && "ring-1 ring-inset ring-warn/50",
                )}
              >
                {!askExpanded && (
                  <ShellModeNotice
                    text={text}
                    permission={isDraft ? draftPermission : info?.permission}
                  />
                )}
                <PastePreviews
                  pastes={visiblePastes}
                  imageCount={imageCount}
                  onChange={(id, content) =>
                    useComposer.getState().updatePaste(draftKey, id, content)
                  }
                  onRemove={(id) => useComposer.getState().removePaste(draftKey, id)}
                />

                {!askExpanded && (
                  <PersonalAttachments sessionId={sessionId} base={base + images.length} />
                )}
                <PersonalDialog sessionId={sessionId} />
                <FoldPanel open={images.length > 0 && !acceptsImages}>
                  <div className="px-3 pt-3">
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <Alert variant="warning" className="px-3 py-2" tabIndex={0}>
                          <TriangleAlertIcon />
                          <AlertDescription>{t("cb.images_disabled")}</AlertDescription>
                        </Alert>
                      </TooltipTrigger>
                      <TooltipContent>{t("cb.model_no_images")}</TooltipContent>
                    </Tooltip>
                  </div>
                </FoldPanel>
                {images.length > 0 && (
                  <Attachments variant="grid" className="px-3 pt-3">
                    {images.map((image, index) => (
                      <DraftImage
                        key={image.id}
                        draftKey={draftKey}
                        image={image}
                        index={index}
                        acceptsImages={acceptsImages}
                        onAnnotate={() => editDraftImage(image)}
                      />
                    ))}
                  </Attachments>
                )}

                {files.length > 0 && (
                  <Attachments variant="inline" className="px-3 pt-3">
                    {files.map((file) => (
                      <Attachment
                        key={file.id}
                        data={{
                          id: file.id,
                          type: "file",
                          url: "",
                          filename: `#${file.name}`,
                          mediaType: "application/octet-stream",
                        }}
                        onRemove={() => useComposer.getState().removeFile(draftKey, file.id)}
                        title={
                          file.path ?? (file.uploading ? t("cb.uploading") : t("cb.file_pending"))
                        }
                      >
                        <AttachmentPreview
                          fallbackIcon={
                            file.uploading ? (
                              <Loader2Icon className="size-3 animate-spin text-muted-foreground" />
                            ) : (
                              <FileTypeIcon name={file.name} className="size-3" />
                            )
                          }
                        />
                        <MediaPreview file={file} inputs={askExpanded ? [] : model?.inputs} />
                        <AttachmentInfo />
                        <span className="shrink-0 text-2xs text-muted-foreground tabular-nums">
                          {formatBytes(file.size)}
                        </span>
                        <AttachmentRemove label={t("cb.remove_file", { name: file.name })} />
                      </Attachment>
                    ))}
                  </Attachments>
                )}

                {dictation.phase !== "idle" && (
                  <div className="flex items-center justify-between gap-2 pt-2 pr-3 pl-4">
                    <span role="status" className="text-xs text-muted-foreground">
                      {t(`cb.dictation_${dictation.phase}`)}
                    </span>
                    <IconButton
                      label={t("cb.cancel_dictation")}
                      onPointerDown={(event) => event.preventDefault()}
                      onClick={dictation.cancel}
                    >
                      <XIcon />
                    </IconButton>
                  </div>
                )}
                <div ref={editorBoxRef}>
                  {/* 切换草稿时复用 CodeMirror 视图并重建 EditorState，隔离撤销栈且避免整实例销毁重建。 */}
                  <LazyComposerEditor
                    draftKey={draftKey}
                    ref={editorRef}
                    value={text}
                    dictating={dictation.active}
                    historyPreview={draftBeforePreview(draft) !== draft}
                    chips={stableChips}
                    placeholder={placeholder}
                    ghostHint={ghostHint}
                    className={cn("text-sm leading-6 text-foreground", bashMode && "font-mono")}
                    minHeight={askExpanded ? 44 : inline ? 76 : 64}
                    maxHeight={askExpanded ? ASK_EDITOR_MAX_HEIGHT : MAX_HEIGHT}
                    attributes={{
                      "aria-label": askExpanded
                        ? t("req.notes", { n: askIndex + 1 })
                        : t("cb.input"),
                      "aria-autocomplete": "list",
                      ...(touch && { enterkeyhint: "enter" }),
                      ...(activeOverlay === "commands" ||
                      activeOverlay === "args" ||
                      activeOverlay === "resources"
                        ? {
                            "aria-controls": suggestionsId,
                            ...(activeIndex >= 0
                              ? { "aria-activedescendant": `${suggestionsId}-${activeIndex}` }
                              : {}),
                          }
                        : {}),
                    }}
                    onChange={onEditorChange}
                    onCursor={onEditorCursor}
                    onBlur={onEditorBlur}
                    onChipClick={onChipClick}
                    onKeyDown={onKeyDown}
                    onPaste={onPaste}
                    onCopy={onCopy}
                  />
                </div>

                <FoldPanel open={showInlineHint}>
                  {displayInlineHint && (
                    <CommandParamHint
                      state={displayInlineHint}
                      missingError={missingParamError}
                      onDismiss={dismissInlineHint}
                    />
                  )}
                </FoldPanel>

                {displayParsedCommand && (
                  <CommandChipEditor
                    open={chipEditorOpen && Boolean(parsedCommand?.editable)}
                    side={inline ? "bottom" : "top"}
                    parsed={displayParsedCommand}
                    text={text}
                    ctx={commandCtx}
                    currentModel={info?.model}
                    getAnchorElement={getChipAnchor}
                    onApply={applyChipEdit}
                    onClose={closeChipEditor}
                  />
                )}

                <div
                  className={cn(
                    COMPOSER_TOOLBAR,
                    askExpanded ? "min-h-11 pb-1.5" : "min-h-12 pb-2",
                  )}
                >
                  <input
                    ref={fileInputRef}
                    type="file"
                    multiple
                    hidden
                    onChange={(event) => {
                      const files = [...(event.target.files ?? [])];
                      event.target.value = "";
                      void addFiles(files);
                    }}
                  />
                  <AddContextMenu
                    key={sessionId}
                    sessionId={isDraft ? undefined : sessionId}
                    disabled={reading}
                    canCommand={!askExpanded && !bashMode && !parsedCommand}
                    hideCommands={askExpanded}
                    canSkill={!bashMode && (!isDraft || Boolean(effectiveCwd))}
                    onUpload={() => fileInputRef.current?.click()}
                    onBrowseServer={browseServer}
                    onDrawSketch={openDrawSketch}
                    onInsert={insertTrigger}
                    onInsertRef={(uri) => insertRef(uri)}
                    onClose={() => editorRef.current?.focus()}
                  />
                  <BrowserSource sessionId={sessionId} />
                  {!askExpanded && (
                    <>
                      <SessionOptions sessionId={sessionId} />
                      <PlanToggle sessionId={sessionId} disabled={running} />
                    </>
                  )}

                  <div className={COMPOSER_ACTIONS}>
                    {askExpanded && activeAsk ? (
                      <>
                        {dictationButton}
                        {activeAsk.questions.length > 1 && (
                          <div className="mr-1 flex items-center gap-0.5">
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <button
                                  type="button"
                                  disabled={askIndex <= 0}
                                  aria-label={t("req.prev")}
                                  onClick={() =>
                                    useAsk
                                      .getState()
                                      .setIndex(activeAsk.request_id, Math.max(0, askIndex - 1))
                                  }
                                  className="flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground disabled:pointer-events-none disabled:opacity-35"
                                >
                                  <ChevronLeftIcon className="size-3.5" />
                                </button>
                              </TooltipTrigger>
                              <TooltipContent side="top">{t("req.prev")}</TooltipContent>
                            </Tooltip>
                            <span className="px-1 text-xs tabular-nums text-text-tertiary">
                              {askIndex + 1}/{activeAsk.questions.length}
                            </span>
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <button
                                  type="button"
                                  disabled={askIsLast}
                                  aria-label={t("req.next")}
                                  onClick={() =>
                                    useAsk
                                      .getState()
                                      .setIndex(
                                        activeAsk.request_id,
                                        Math.min(activeAsk.questions.length - 1, askIndex + 1),
                                      )
                                  }
                                  className="flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground disabled:pointer-events-none disabled:opacity-35"
                                >
                                  <ChevronRightIcon className="size-3.5" />
                                </button>
                              </TooltipTrigger>
                              <TooltipContent side="top">{t("req.next")}</TooltipContent>
                            </Tooltip>
                          </div>
                        )}
                        {askShowSubmit ? (
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <button
                                type="button"
                                onClick={submitAsk}
                                disabled={!askCanSubmit}
                                className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full bg-primary px-3.5 text-xs font-medium text-primary-foreground transition-colors hover:bg-primary/85 motion-safe:active:scale-95 disabled:bg-text-tertiary disabled:text-card"
                              >
                                <span className="@max-[17em]/composer:sr-only">
                                  {t("req.submit")}
                                </span>
                                <ArrowUpIcon className="size-3.5" strokeWidth={2.2} />
                              </button>
                            </TooltipTrigger>
                            <TooltipContent side="top">
                              {askUploading
                                ? t("cb.uploading")
                                : askAllAnswered
                                  ? t(touch ? "req.submit" : "req.submit_hint")
                                  : t("req.complete_all")}
                            </TooltipContent>
                          </Tooltip>
                        ) : (
                          <button
                            type="button"
                            onClick={() =>
                              useAsk
                                .getState()
                                .setIndex(
                                  activeAsk.request_id,
                                  Math.min(activeAsk.questions.length - 1, askIndex + 1),
                                )
                            }
                            className={cn(
                              "inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full px-3.5 text-xs font-medium transition-colors motion-safe:active:scale-95",
                              askCurrentAnswered
                                ? "bg-primary text-primary-foreground hover:bg-primary/85"
                                : "bg-secondary text-foreground hover:bg-accent",
                            )}
                          >
                            <span className="@max-[17em]/composer:sr-only">{t("req.next")}</span>
                            <ArrowRightIcon className="size-3.5" strokeWidth={2} />
                          </button>
                        )}
                      </>
                    ) : (
                      <>
                        <ModelControls sessionId={sessionId} />
                        {dictationButton}
                        {running && !canSend ? null : running && !bashMode && !compacting ? (
                          // 运行中有草稿：左半排队，右半按偏好补充或中断。
                          <ButtonGroup key="btn-split" className="moc-fade-in ml-1 shrink-0">
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <Button
                                  variant="secondary"
                                  size="icon-sm"
                                  onClick={() => send(false, "queue")}
                                  className="rounded-full pl-1 motion-safe:active:scale-95 @min-xs/composer:w-9"
                                  aria-label={t("cb.queue_send")}
                                >
                                  <ListPlusIcon className="size-4" />
                                </Button>
                              </TooltipTrigger>
                              <TooltipContent side="top">
                                {touch ? t("cb.queue_send") : t("cb.queue_hint", { key: queueKey })}
                              </TooltipContent>
                            </Tooltip>
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <Button
                                  size="icon-sm"
                                  onClick={() => send(false, "active")}
                                  className="rounded-full pr-1 hover:bg-primary/85 motion-safe:active:scale-95 @min-xs/composer:w-9"
                                  aria-label={activeLabel}
                                >
                                  <ArrowUpIcon className="size-4" strokeWidth={2.4} />
                                </Button>
                              </TooltipTrigger>
                              <TooltipContent side="top">
                                {touch
                                  ? activeLabel
                                  : t(`cb.${runningEnter}_hint`, { key: activeKey })}
                              </TooltipContent>
                            </Tooltip>
                          </ButtonGroup>
                        ) : (
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <button
                                key="btn-send"
                                type="button"
                                onClick={() => send()}
                                disabled={!canSend}
                                className="moc-fade-in ml-1 flex size-8 shrink-0 items-center justify-center rounded-full bg-primary text-primary-foreground transition-colors hover:bg-primary/85 motion-safe:active:scale-95 disabled:bg-text-tertiary disabled:text-card"
                                aria-label={t(compacting ? "cb.queue_send" : "cb.send")}
                              >
                                {compacting ? (
                                  <ListPlusIcon className="size-4" />
                                ) : (
                                  <ArrowUpIcon className="size-4" strokeWidth={2.4} />
                                )}
                              </button>
                            </TooltipTrigger>
                            <TooltipContent side="top">
                              {t(compacting ? "cb.queue_send" : touch ? "cb.send" : "cb.send_hint")}
                            </TooltipContent>
                          </Tooltip>
                        )}
                      </>
                    )}
                    {running && !readOnly && (
                      <Tooltip>
                        <TooltipTrigger asChild>
                          <Button
                            type="button"
                            size="icon-sm"
                            variant="destructive"
                            onClick={stop}
                            className="moc-fade-in ml-1 shrink-0 rounded-full motion-safe:active:scale-95"
                            aria-label={t("cb.stop_gen")}
                          >
                            <SquareIcon className="size-3 fill-current" />
                          </Button>
                        </TooltipTrigger>
                        <TooltipContent side="top">{t("cb.stop_gen")}</TooltipContent>
                      </Tooltip>
                    )}
                  </div>
                </div>
              </div>
            </PopoverAnchor>
            {overlayPayload?.kind === "commands" && (
              <CommandMenu
                id={suggestionsId}
                side={inline ? "bottom" : "top"}
                entries={overlayPayload.entries}
                active={activeIndex}
                focusPane={focusPane}
                subActive={subActiveIndex}
                ctx={commandMenuCtx}
                onPickCommand={pickCommand}
                onHoverCommand={(index) => {
                  setActiveIndex(index);
                  setFocusPane("list");
                  setSubActiveIndex(-1);
                }}
                onPickSubAction={pickSubAction}
                onHoverSubAction={(index) => {
                  setFocusPane("sub");
                  setSubActiveIndex(index);
                }}
                inputRef={editorBoxRef}
              />
            )}
            {overlayPayload?.kind === "args" && (
              <CommandArgMenu
                id={suggestionsId}
                side={inline ? "bottom" : "top"}
                state={overlayPayload.state}
                active={activeIndex}
                onPick={pickArgChoice}
                onHover={setActiveIndex}
                onRunDefault={() => send()}
                inputRef={editorBoxRef}
              />
            )}
            {overlayPayload?.kind === "resources" && (
              <SuggestionMenu
                id={suggestionsId}
                side={inline ? "bottom" : "top"}
                wide
                heading={t(overlayPayload.heading)}
                items={overlayPayload.items}
                active={activeIndex}
                onPick={pickResource}
                onHover={setActiveIndex}
                inputRef={editorBoxRef}
              />
            )}
            {overlayPayload?.kind === "models" && (
              <PopoverContent
                align="start"
                side={inline ? "bottom" : "top"}
                sideOffset={8}
                collisionPadding={12}
                onCloseAutoFocus={(event) => {
                  event.preventDefault();
                  editorRef.current?.focus();
                }}
                className="flex max-h-(--radix-popover-content-available-height) w-72 max-w-[calc(100vw-2rem)] flex-col overflow-hidden p-0"
              >
                <PickerPanel
                  selector=""
                  initialSearch={overlayPayload.query}
                  specials={overlayPayload.mode === "compact" ? compactCurrentSpecials : undefined}
                  readOnly
                  allowFusion={false}
                  showManage={false}
                  onPick={(selector) => {
                    if (overlayPayload.mode === "compact") {
                      pickCompactModel(overlayPayload.prefix, selector);
                    } else {
                      pickModelUri(selector);
                    }
                  }}
                  onClose={() => {
                    setDismissedAt(text);
                    window.requestAnimationFrame(() => editorRef.current?.focus());
                  }}
                />
              </PopoverContent>
            )}
          </Popover>
        </div>
      </div>
    </ComposerDock>
  );
}
