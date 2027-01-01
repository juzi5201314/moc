// 「+」菜单：附件、命令与技能、当前会话的 Plans 与面向用户的 Artifacts 子菜单。
// 不再暴露 history:// 等面向模型的内部协议，点选计划或工件直接插入为可读引用胶囊。

import {
  BookOpenIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ClipboardListIcon,
  CodeXmlIcon,
  DatabaseIcon,
  FileCode2Icon,
  FileTextIcon,
  GlobeIcon,
  ImageIcon,
  ListChecksIcon,
  PackageIcon,
  PencilIcon,
  PenToolIcon,
  PlusIcon,
  ServerIcon,
  SquareSlashIcon,
  UploadIcon,
} from "lucide-react";
import { useMemo, useRef, useState } from "react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import {
  buildSessionArtifacts,
  buildSessionPlans,
  fetchSessionArtifactsAndPlans,
  type RawResourceArtifact,
  type SessionArtifactItem,
} from "@/lib/session-artifacts";
import { cn } from "@/lib/utils";
import type { ResourceListEntry } from "@/protocol/types";
import { rememberResourceTitles } from "@/store/files";
import { personal } from "@/store/personal-browser";
import { useTranscript } from "@/store/transcript";
import { CHIP } from "./composer-layout";
import { BrowserChoices } from "./personal-browser";

function ArtifactMenuIcon({ item }: { item: SessionArtifactItem }) {
  if (item.kind === "plan") return <ListChecksIcon />;
  if (item.kind === "widget") return <CodeXmlIcon />;
  if (item.kind === "sketch") return <PencilIcon />;
  switch (item.subtype) {
    case "image":
      return <ImageIcon />;
    case "data":
      return <DatabaseIcon />;
    case "code":
      return <FileCode2Icon />;
    default:
      return <FileTextIcon />;
  }
}

export function AddContextMenu({
  disabled,
  canCommand,
  hideCommands = false,
  canSkill,
  sessionId,
  onUpload,
  onBrowseServer,
  onDrawSketch,
  onInsert,
  onInsertRef,
  onClose,
}: {
  disabled: boolean;
  /** 非 Ask、非 Bash 且草稿开头尚未挂载命令时即可触发命令补全。 */
  canCommand: boolean;
  /** Ask 补充输入模式下屏蔽斜杠命令，直接隐藏 Commands 项。 */
  hideCommands?: boolean;
  /** 草稿选定工作目录后即可补全技能。 */
  canSkill: boolean;
  /** 草稿不查询或展示会话产物。 */
  sessionId?: string;
  /** 浏览器文件框：选前端本地文件，上传到会话目录。 */
  onUpload: () => void;
  /** 服务端文件选取器：直接引用 core 所在机器上的文件，不复制。 */
  onBrowseServer: () => void;
  /** 打开矢量草图画板：绘制完成后附到输入框。 */
  onDrawSketch?: () => void;
  /** 插入触发前缀（`/` 或 `$`），打开对应输入框补全浮层。 */
  onInsert: (prefix: string) => void;
  /** 插入具体会话引用（Plan / Artifact URI），在输入框内立即成形为可读胶囊。 */
  onInsertRef: (uri: string) => void;
  /** 菜单关闭后把焦点还给输入框，插入前缀或引用后可直接接着打字。 */
  onClose: () => void;
}) {
  const t = useT();
  const [menuOpen, setMenuOpen] = useState(false);
  const [drill, setDrill] = useState<"browser" | "plans" | "artifacts" | null>(null);
  const key = sessionId ?? "draft-session";
  const narrow = menuOpen && window.innerWidth < 560;
  const drillItem = useRef<HTMLDivElement>(null);
  const showDrill = (next: "browser" | "plans" | "artifacts" | null) => {
    setDrill(next);
    requestAnimationFrame(() => drillItem.current?.focus());
  };
  const plans = useTranscript((state) =>
    sessionId ? state.metaBySession[sessionId]?.plans : undefined,
  );
  const blocks = useTranscript((state) =>
    sessionId && menuOpen ? state.streamBySession[sessionId]?.blocks : undefined,
  );
  // 插入推迟到菜单完全关闭：菜单的外部点击层还在时弹出补全，补全会被当作外部交互立刻关掉
  const pending = useRef<(() => void) | null>(null);
  const defer = (action: () => void) => () => {
    pending.current = action;
  };
  const insert = (prefix: string) => defer(() => onInsert(prefix));
  const insertRef = (uri: string) => defer(() => onInsertRef(uri));

  const [planFiles, setPlanFiles] = useState<ResourceListEntry[]>([]);
  const [artifactEntries, setArtifactEntries] = useState<RawResourceArtifact[]>([]);
  const request = useRef(0);

  // 每次打开仅拉取面向用户的 Plans 与 4 类交付物，忽略迟到结果；同一会话重开保留上次列表高度。
  const onOpenChange = async (open: boolean) => {
    setMenuOpen(open);
    if (!open) setDrill(null);
    const seq = ++request.current;
    if (!open || !sessionId) return;
    const { planFiles: nextPlanFiles, artifacts } = await fetchSessionArtifactsAndPlans(sessionId);
    if (seq !== request.current) return;
    setPlanFiles(nextPlanFiles);
    setArtifactEntries(artifacts);
    rememberResourceTitles(sessionId, artifacts);
  };

  const planItems = useMemo(
    () => (sessionId ? buildSessionPlans(plans, planFiles, t) : []),
    [sessionId, plans, planFiles, t],
  );
  const artifactItems = useMemo(
    () => (sessionId && menuOpen ? buildSessionArtifacts(artifactEntries, blocks, t) : []),
    [sessionId, menuOpen, artifactEntries, blocks, t],
  );
  const hasSessionDeliverables = planItems.length > 0 || artifactItems.length > 0;

  const renderDeliverableItems = (items: SessionArtifactItem[]) =>
    items.map((item) => (
      <DropdownMenuItem key={item.key} onSelect={insertRef(item.uri)} title={item.uri}>
        <ArtifactMenuIcon item={item} />
        <span className="min-w-0 flex-1 truncate">{item.label}</span>
        {item.meta && <span className="shrink-0 text-2xs text-text-tertiary">{item.meta}</span>}
      </DropdownMenuItem>
    ));

  return (
    <DropdownMenu onOpenChange={onOpenChange}>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              disabled={disabled}
              className={cn(CHIP, "w-8 justify-center px-0")}
              aria-label={t("ac.title")}
            >
              <PlusIcon className="size-4" />
            </button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="top">{t("ac.hint")}</TooltipContent>
      </Tooltip>
      <DropdownMenuContent
        align="start"
        side="top"
        sideOffset={8}
        className={cn("p-1", drill === "plans" || drill === "artifacts" ? "w-72" : "w-56")}
        onEscapeKeyDown={(event) => {
          if (drill) {
            event.preventDefault();
            showDrill(null);
          }
        }}
        // 关闭后焦点交给输入框而不是「+」
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          if (!personal(key).dialog) onClose();
          pending.current?.();
          pending.current = null;
        }}
      >
        {drill ? (
          <DropdownMenuGroup>
            <DropdownMenuItem
              ref={drillItem}
              onSelect={(e) => {
                e.preventDefault();
                showDrill(null);
              }}
            >
              <ChevronLeftIcon />
              {t("personal.back")}
            </DropdownMenuItem>
            {drill === "browser" ? (
              <BrowserChoices sessionId={key} />
            ) : (
              <div className="max-h-72 overflow-y-auto">
                {renderDeliverableItems(drill === "plans" ? planItems : artifactItems)}
              </div>
            )}
          </DropdownMenuGroup>
        ) : (
          <>
            <DropdownMenuGroup>
              <DropdownMenuItem onSelect={onUpload}>
                <UploadIcon />
                {t("ac.upload")}
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={defer(onBrowseServer)}>
                <ServerIcon />
                {t("ac.server")}
              </DropdownMenuItem>
              {onDrawSketch && (
                <DropdownMenuItem onSelect={defer(onDrawSketch)}>
                  <PenToolIcon />
                  {t("ac.draw_sketch")}
                </DropdownMenuItem>
              )}
              {narrow ? (
                <DropdownMenuItem
                  ref={drillItem}
                  onKeyDown={(e) => {
                    if (e.key === "ArrowRight") {
                      e.preventDefault();
                      showDrill("browser");
                    }
                  }}
                  onSelect={(e) => {
                    e.preventDefault();
                    showDrill("browser");
                  }}
                >
                  <GlobeIcon />
                  Browser
                  <ChevronRightIcon className="ml-auto" />
                </DropdownMenuItem>
              ) : (
                <DropdownMenuSub>
                  <DropdownMenuSubTrigger>
                    <GlobeIcon />
                    Browser
                  </DropdownMenuSubTrigger>
                  <DropdownMenuSubContent sideOffset={6} className="w-56 p-1">
                    <DropdownMenuGroup>
                      <BrowserChoices sessionId={key} />
                    </DropdownMenuGroup>
                  </DropdownMenuSubContent>
                </DropdownMenuSub>
              )}
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
            <DropdownMenuGroup>
              {!hideCommands && (
                <DropdownMenuItem disabled={!canCommand} onSelect={insert("/")}>
                  <SquareSlashIcon />
                  {t("ac.commands")}
                  <DropdownMenuShortcut aria-hidden>/</DropdownMenuShortcut>
                </DropdownMenuItem>
              )}
              <DropdownMenuItem disabled={!canSkill} onSelect={insert("$")}>
                <BookOpenIcon />
                {t("ac.skills")}
                <DropdownMenuShortcut aria-hidden>$</DropdownMenuShortcut>
              </DropdownMenuItem>
            </DropdownMenuGroup>
            {hasSessionDeliverables && (
              <>
                <DropdownMenuSeparator />
                <DropdownMenuGroup>
                  {planItems.length > 0 &&
                    (narrow ? (
                      <DropdownMenuItem
                        onKeyDown={(e) => {
                          if (e.key === "ArrowRight") {
                            e.preventDefault();
                            showDrill("plans");
                          }
                        }}
                        onSelect={(e) => {
                          e.preventDefault();
                          showDrill("plans");
                        }}
                      >
                        <ClipboardListIcon />
                        <span className="min-w-0 flex-1 truncate">{t("ac.plans")}</span>
                        <span className="shrink-0 text-2xs tabular-nums text-text-tertiary">
                          {planItems.length}
                        </span>
                        <ChevronRightIcon />
                      </DropdownMenuItem>
                    ) : (
                      <DropdownMenuSub>
                        <DropdownMenuSubTrigger>
                          <ClipboardListIcon />
                          <span className="min-w-0 flex-1 truncate">{t("ac.plans")}</span>
                          <span className="shrink-0 text-2xs tabular-nums text-text-tertiary">
                            {planItems.length}
                          </span>
                        </DropdownMenuSubTrigger>
                        <DropdownMenuSubContent
                          sideOffset={6}
                          className="max-h-72 w-72 overflow-y-auto p-1"
                        >
                          {renderDeliverableItems(planItems)}
                        </DropdownMenuSubContent>
                      </DropdownMenuSub>
                    ))}
                  {artifactItems.length > 0 &&
                    (narrow ? (
                      <DropdownMenuItem
                        onKeyDown={(e) => {
                          if (e.key === "ArrowRight") {
                            e.preventDefault();
                            showDrill("artifacts");
                          }
                        }}
                        onSelect={(e) => {
                          e.preventDefault();
                          showDrill("artifacts");
                        }}
                      >
                        <PackageIcon />
                        <span className="min-w-0 flex-1 truncate">{t("ac.artifacts")}</span>
                        <span className="shrink-0 text-2xs tabular-nums text-text-tertiary">
                          {artifactItems.length}
                        </span>
                        <ChevronRightIcon />
                      </DropdownMenuItem>
                    ) : (
                      <DropdownMenuSub>
                        <DropdownMenuSubTrigger>
                          <PackageIcon />
                          <span className="min-w-0 flex-1 truncate">{t("ac.artifacts")}</span>
                          <span className="shrink-0 text-2xs tabular-nums text-text-tertiary">
                            {artifactItems.length}
                          </span>
                        </DropdownMenuSubTrigger>
                        <DropdownMenuSubContent
                          sideOffset={6}
                          className="max-h-72 w-72 overflow-y-auto p-1"
                        >
                          {renderDeliverableItems(artifactItems)}
                        </DropdownMenuSubContent>
                      </DropdownMenuSub>
                    ))}
                </DropdownMenuGroup>
              </>
            )}
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
